//! Bounded block evaluation with delivery in input order.
use crate::{
    records::{BLOCK_BYTES, Records},
    stream::{self, Buffers, Config},
};
use std::{
    io::{self, Read, Write},
    sync::mpsc,
    thread,
};

const CHUNK_BYTES: usize = 64 * 1024;
enum Delivery {
    Output(Vec<u8>),
    Error(io::Error),
    Done(Option<u8>, io::Result<()>),
}
struct Chunks(mpsc::SyncSender<Delivery>);

impl Write for Chunks {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        // Large individual results must not bypass the delivery bound.
        let len = bytes.len().min(CHUNK_BYTES);
        self.0
            .send(Delivery::Output(bytes[..len].to_vec()))
            .map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(len)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    reader: impl Read + Send + 'static,
    output: &mut impl Write,
    expression: &jx::Expression,
    buffers: &mut Buffers,
    config: &Config,
    source: &str,
    threads: Option<usize>,
) -> io::Result<()> {
    let workers = threads.unwrap_or_else(|| {
        thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(2).max(1))
    });
    run_workers(
        reader,
        output,
        expression,
        buffers,
        config,
        source,
        workers,
        threads.is_none(),
    )
}

/// `auto` evaluates on the calling thread and flushes each block until the
/// input outgrows one block, so a paused producer sees its output whatever
/// the worker count. With one worker it never starts a pool.
#[allow(clippy::too_many_arguments)]
fn run_workers(
    reader: impl Read + Send + 'static,
    output: &mut impl Write,
    expression: &jx::Expression,
    buffers: &mut Buffers,
    config: &Config,
    source: &str,
    threads: usize,
    auto: bool,
) -> io::Result<()> {
    if threads == 1 && !auto {
        return stream::run(reader, output, expression, buffers, config, source);
    }
    let mut records = Records::new(reader, config.record_bytes);
    let mut pending = None;
    if auto {
        while let Some(block) = records.next_block()? {
            if threads > 1 && records.read_bytes > BLOCK_BYTES {
                pending = Some(block);
                break;
            }
            stream::run_records(
                Records::from_block(block, config.record_bytes),
                output,
                expression,
                buffers,
                config,
                |error| eprintln!("jx: {source}: {error}"),
            )?;
            output.flush()?;
        }
        if pending.is_none() {
            return Ok(());
        }
    }
    let (ordered_tx, ordered_rx) = mpsc::sync_channel(threads.saturating_mul(2));
    let mut workers = Vec::new();
    let mut inputs = Vec::new();
    for _ in 0..threads {
        let (tx, rx) = mpsc::sync_channel::<((usize, Vec<u8>), mpsc::SyncSender<Delivery>)>(1);
        inputs.push(tx);
        let expression = expression.clone();
        let config = *config;
        workers.push(thread::spawn(move || {
            let mut buffers = Buffers::default();
            while let Ok((block, reply)) = rx.recv() {
                let mut output = io::BufWriter::with_capacity(CHUNK_BYTES, Chunks(reply.clone()));
                buffers.last_status = None;
                let result = stream::run_records(
                    Records::from_block(block, config.record_bytes),
                    &mut output,
                    &expression,
                    &mut buffers,
                    &config,
                    |error| drop(reply.send(Delivery::Error(error))),
                );
                // Flush successful values even when evaluation later fails.
                let done = Delivery::Done(buffers.last_status, result.and(output.flush()));
                if reply.send(done).is_err() {
                    break;
                }
            }
        }));
    }
    let reader = thread::spawn(move || {
        let mut worker = 0;
        loop {
            let block = match pending.take() {
                Some(block) => Ok(Some(block)),
                None => records.next_block(),
            };
            if matches!(block, Ok(None)) {
                break;
            }
            let (reply, result) = mpsc::sync_channel(1);
            if ordered_tx.send(result).is_err() {
                break;
            }
            match block {
                Ok(Some(block)) => {
                    if inputs[worker].send((block, reply)).is_err() {
                        break;
                    }
                    worker = (worker + 1) % threads;
                }
                Err(error) => {
                    let _ = reply.send(Delivery::Done(None, Err(error)));
                    break;
                }
                Ok(None) => unreachable!(),
            }
        }
    });
    for result in ordered_rx {
        loop {
            let delivery = result
                .recv()
                .map_err(|_| io::Error::other("worker stopped"))?;
            match delivery {
                Delivery::Output(bytes) => {
                    output.write_all(&bytes)?;
                    output.flush()?;
                }
                Delivery::Error(error) => eprintln!("jx: {source}: {error}"),
                Delivery::Done(status, result) => {
                    buffers.last_status = status.or(buffers.last_status);
                    result?;
                    break;
                }
            }
        }
    }
    // An error drops the queues without waiting for a reader blocked on a pipe.
    // The CLI can then exit even if its upstream producer has paused.
    reader
        .join()
        .map_err(|_| io::Error::other("reader stopped"))?;
    for worker in workers {
        worker
            .join()
            .map_err(|_| io::Error::other("worker stopped"))?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "parallel_tests.rs"]
mod tests;
