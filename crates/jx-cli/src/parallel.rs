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

#[derive(Default)]
struct Delivery {
    output: Vec<u8>,
    errors: Vec<String>,
    status: Option<u8>,
    error: Option<io::Error>,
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
    let auto = threads.is_none();
    let threads = threads.unwrap_or_else(|| {
        thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(2).max(1))
    });
    if threads == 1 {
        return stream::run(reader, output, expression, buffers, config, source);
    }
    let mut records = Records::new(reader, config.record_bytes);
    let mut pending = None;
    if auto {
        while let Some(block) = records.next_block()? {
            if records.read_bytes > BLOCK_BYTES {
                pending = Some(block);
                break;
            }
            stream::run_records(
                &mut Records::from_block(block, config.record_bytes),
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
        let (tx, rx) = mpsc::sync_channel::<((usize, Vec<u8>), mpsc::Sender<Delivery>)>(1);
        inputs.push(tx);
        let expression = expression.clone();
        let config = *config;
        workers.push(thread::spawn(move || {
            let mut buffers = Buffers::default();
            while let Ok((block, reply)) = rx.recv() {
                let mut delivery = Delivery::default();
                buffers.last_status = None;
                delivery.error = stream::run_records(
                    &mut Records::from_block(block, config.record_bytes),
                    &mut delivery.output,
                    &expression,
                    &mut buffers,
                    &config,
                    |error| delivery.errors.push(error.to_string()),
                )
                .err();
                delivery.status = buffers.last_status;
                if reply.send(delivery).is_err() {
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
            let (reply, result) = mpsc::channel();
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
                    let _ = reply.send(Delivery {
                        error: Some(error),
                        ..Default::default()
                    });
                    break;
                }
                Ok(None) => unreachable!(),
            }
        }
    });
    for result in ordered_rx {
        let delivery = result
            .recv()
            .map_err(|_| io::Error::other("worker stopped"))?;
        output.write_all(&delivery.output)?;
        output.flush()?;
        for error in delivery.errors {
            eprintln!("jx: {source}: {error}");
        }
        if delivery.status.is_some() {
            buffers.last_status = delivery.status;
        }
        if let Some(error) = delivery.error {
            return Err(error);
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
