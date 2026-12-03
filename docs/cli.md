# Using the CLI

`jx` compiles one expression, then processes independent JSON values in order.
Input may be NDJSON, pretty-printed multi-line JSON, or concatenated JSON
values. Diagnostics go to stderr; JSON (or raw UTF-8 with `-r`) results go to
stdout. See [installation and releases](https://github.com/jo-cube/jx/blob/main/docs/releases.md)
for the verified Unix installer, Windows downloads and source builds.

```sh
printf '%s\n' '{"customer":{"id":42}}' | jx 'customer.id'
jx -r 'database.host' config.json
jx '{"id":id,"total":$sum(items[price>10].price)}' records.ndjson > results.ndjson
jx -f transform.jsonata --max-work 100000 first.ndjson - second.ndjson
jx -s '$sum($.amount)' orders.ndjson
```

No files, or a `-` argument, reads stdin. Files and stdin are processed in argument
order. By default the CLI stops on the first error and uses bounded backpressure;
without `-s`, it never reads a complete file into memory.

## Expressions and input

```text
jx [OPTIONS] EXPRESSION [FILE ...]
jx [OPTIONS] -f PROGRAM [FILE ...]
```

Options may appear anywhere until `--`; after it, every argument is positional.
Use `--` before an expression or file name starting with `-`. Long options with
values accept `--name value` or `--name=value`. Short flags cluster (`-rn`), and
`-f` accepts an attached path (`-fprogram.jsonata`). With `-f`, every positional
argument is an input file, including those before `-f`. Source is UTF-8; file
names use native platform paths. Expression files can contain newlines and comments:

```text
/* transform.jsonata */
{
  "customer": customer.id,
  "total": $sum(items.(price * quantity))
}
```

Input may contain one or more UTF-8 JSON values separated by arbitrary
whitespace (including NDJSON, CRLF, pretty-printed multi-line documents, or
concatenated values). `--max-record-bytes` bounds each input JSON value (or the
combined array in `-s` mode) without reading unbounded input. Every record is
completely validated, including fields the expression does not use.

POSIX shells and PowerShell generally use single quotes around JSONata to protect `$`
and other operators. Complex programs are easier with `-f`, especially in `cmd.exe`
where `%` expands and quoting differs. `jx` writes UTF-8 directly; a shell's redirection
encoding is a separate concern.

## Result shape

| Result | Output |
| --- | --- |
| Missing | No output |
| Null or scalar | One JSON value (or unquoted UTF-8 string with `-r`) |
| JSONata sequence | One value per item, in order |
| Array or object | One JSON value, including empty containers |

`jx 'items.id'` can emit several values per record. Use `[items.id]` to construct one
array, or `items.id[]` to retain a sequence's singleton shape; missing still stays missing
with retention. These forms have different JSONata flattening rules.

Compact output can preserve numeric/escape spelling and duplicate keys. `$string` is a
separate language conversion, not a way to obtain byte-preserving CLI output.
Function values have no JSON encoding and cause serialization failure.

Each result finishes serialization in a reused bounded buffer before it is
written. Failure leaves no partial result; earlier complete results from the same
record or previous records remain. This is not a transaction over a record/file.
An underlying I/O error can interrupt a write. Input/result buffers are bounded, but
retained engine values can require additional memory.

## Options and limits

| Option | Behavior |
| --- | --- |
| `-f`, `--from-file PATH` | Read the expression from a file |
| `--vars OBJECT\|@PATH` | Strict JSON object bound as `$vars`; `@PATH` reads a UTF-8 file |
| `-r`, `--raw-output` | Emit string results as unquoted UTF-8 text |
| `--pretty` | Pretty-print JSON output with 2-space indentation |
| `--unbuffered` | Flush output after each input value's results |
| `-n`, `--null-input` | Evaluate once with absent input instead of reading input |
| `-s`, `--slurp` | Read all input JSON values into a single JSON array |
| `-e`, `--exit-status` | Set status from the last result written |
| `--check` | Validate CLI options, `$vars`, and expression, then exit |
| `--on-error MODE` | Record error policy: `fail` (default) or `skip` |
| `--max-record-bytes SIZE` | Positive per-value (or slurped array) byte limit; default 1,048,576 |
| `--max-output-bytes SIZE` | Positive per-result serialized byte limit; default 16,777,216 |
| `--max-work N` | Cooperative work budget plus other default evaluation limits, per input record |
| `--threads N` | Positive worker count or `auto` (default); keep output and diagnostic order |
| `-h`, `--help` | Print usage and options |
| `-V`, `--version` | Print package version |

```sh
jx --max-record-bytes 10MiB --max-output-bytes 32MiB '$' large.ndjson
jx --max-work 100000 '$sum(items.price)' records.ndjson
jx -n --vars '{"tax":0.08}' '100 * (1 + $vars.tax)'
```

Sizes accept plain bytes or the case-sensitive binary suffixes `KiB`, `MiB`, and
`GiB` (powers of 1024). Limits must be positive and fit the platform's byte count.
`--max-work` accepts a positive integer without a size suffix.

`--threads` defaults to `auto`: available parallelism minus two, with at least one
worker. The count covers workers; the reader and writer are extra. Input that fits
in one reader block stays sequential with `auto`, and with one worker `auto` never
starts a pool. Except with `--threads 1`, output is flushed as each block finishes, so
a paused producer still sees earlier results. `--threads 1` uses sequential processing
without extra threads and flushes when its output buffer fills or the input ends.
`--unbuffered` flushes after each input value in every mode, for live streams such as
`tail -f events.ndjson | jx --unbuffered 'level' | consumer`; it costs one write per
value. `-n`, `-s`, and `--check` ignore `--threads`.

The reader hands off owned blocks of complete records, retaining a partial record
for its next read. Workers validate, evaluate, and serialize with private scratch;
the writer emits blocks in input order. About two blocks per worker may be in
flight. A pipe hands off complete records after each read, without waiting to fill
a block or reach EOF. Failures stop delivery at the same point as sequential
processing; later blocks are discarded. A downstream broken pipe stops the run.

`--vars` takes an inline strict JSON object or `@PATH` to read one from a UTF-8
file. File read, UTF-8, JSON, and non-object errors identify the path.

```sh
jx -f report.jsonata --vars @policy.json --pretty --threads 6 big.ndjson
if jx -e 'status = "paid"' order.json >/dev/null; then ship; fi
```

Work units are semantic checkpoints, not CPU instructions. Controls are cooperative;
validation finishes first and regex/host calls cannot be interrupted mid-call.
See [compatibility and resource limits](https://github.com/jo-cube/jx/blob/main/docs/compatibility.md).

## Errors and exit status

Diagnostics include expression location or file/line, phase and error kind.

| Status | Meaning |
| --- | --- |
| 0 | Success, including a downstream broken pipe |
| 1 | Input, evaluation, serialization or I/O failure |
| 2 | Usage, program-file, `$vars`, or compilation failure |

Earlier complete outputs are flushed when later work fails. Inspect the exit status when
using output from a partial run. With `--on-error skip`, record validation, evaluation,
and serialization failures are logged to stderr and processing continues.

With `-e` / `--exit-status`, successful evaluation uses the **last item actually
written**, across all records and files. Missing writes nothing and does not
replace an earlier result. A sequence uses its last written item; an array stays
one result. With `-s`, the expression runs once on the combined input array and
its last written item determines the status.

| Status with `-e` | Meaning |
| --- | --- |
| 0 | Last result is neither `false` nor `null`; also a broken pipe |
| 1 | Last result is `false` or `null` |
| 2 | Usage, program-file, `$vars`, or compilation failure |
| 4 | No result was written |
| 5 | Input, evaluation, serialization or I/O failure |

Zero, empty strings, arrays and objects produce status 0. Raw strings `false` and
`null` are strings and produce status 0. Failures take priority over the last
result. Skipped record errors retain the normal successful-run rule, so `-e`
uses the last written result (or 4 if none). `--check` exits 0 after successful
validation even with `-e`.
