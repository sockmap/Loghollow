<img src="logo.svg" width="72" alt="">

# Loghollow

**See to the heart of a very large log.** A local command-line explorer for log files too big for an editor. It only ever reads your logs; its search index lives in a separate cache folder.

- Reads plain and gzip files, and detects JSON Lines, logfmt, common/combined web server logs, timestamped text (ISO, syslog, Apache, nginx) and plain text
- Joins stack traces and other continuation lines into one entry
- Keeps an index that skips parts of a file that cannot match, and updates it when a file grows, is truncated, rotated or edited
- Prints a table or JSON; control characters, terminal escapes and direction overrides are always shown escaped

## Build

Needs Rust 1.89 or newer.

```
cargo build --release
```

The program is `target/release/loghollow`.

## Use

```
loghollow search "level>=warn saved" samples/shop.log -n 2
loghollow search "took_ms>500" samples/shop.jsonl --json
loghollow search "level:error" samples/shop.log --count
loghollow stats samples/shop.log
loghollow histogram "level:error" samples/shop.log --buckets 6
loghollow patterns "" samples/shop.log
loghollow follow "level>=error" app.log
```

`loghollow patterns "level:error" text.log -n 3` on a generated two-million-entry file:

```
    83497  error  [<*>] ERROR loaded cart for user <*> request=<*>
    83399  error  [<*>] ERROR read cache for user <*> request=<*>
    83009  error  [<*>] ERROR sent mail for user <*> request=<*>
```

`search` takes `--tail`, `--limit`, `--count` and `--json`. `--count --scan` counts by reading everything without an index, to check a result. The exit code is 0 with matches, 1 without, 2 on an error.

The index goes to the user cache folder under `loghollow`. Choose another with `--cache-dir DIR`, or keep it in memory with `--no-cache`. Index files are safe to delete.

## Queries

| Write | Meaning |
|---|---|
| `timeout "user 42"` | both texts occur, ignoring ASCII case |
| `a OR b`, `NOT a`, `-a`, `(a OR b) c` | boolean operators; a space means AND |
| `status:500`, `status!=200`, `took_ms>250` | compare a field; numbers compare as numbers |
| `path:/api/*`, `user:*`, `msg~cart` | wildcard, field exists, field contains |
| `level>=warn` | trace, debug, info, warn, error, fatal |
| `time:2026-01-01`, `time>=2026-01-01T10:30`, `time>end-15m` | time ranges; `now` and `end` (newest entry) accept `-15m`, `-2h`, `-1d` |
| `re:"cart.*failed"` | regular expression |
| `@line>100`, `@file:*api*` | line number and file path |

Nested JSON fields are written `http.status`. `!=` needs the field to be present; use `NOT status:200` to include entries without it. Mistakes are pointed at:

```
loghollow: 'loud' is not a level; use trace, debug, info, warn, error or fatal
  user level:loud
             ^^^^
```

## Speed

One run each on a shared 24-core Windows 11 machine, with a generated 254 MB JSON log of 2,000,000 entries and the file already in the system cache:

| Step | Time |
|---|---|
| First open, index built and saved (41 MB) | 1.94 s |
| Find one request id, using the index | 0.06 s |
| Same id with `--scan` (single-threaded) | 1.22 s |
| Count `level:error took_ms>800` (36,413 matches) | 0.11 s |

Make such a file with `cargo run --release --example generate json 2000000 7 big.log`.

## Test

```
cargo test
cargo clippy --all-targets -- -D warnings
```

The main test writes random logs in all five formats, plain and gzip, and checks 240 random queries per format against a full scan. Others cover growth, truncation, rotation, edits, damaged index files, cut-off gzip, hostile bytes and the program itself.

## Limits

- Command line only; there is no web interface.
- Times without a zone are read as UTC, and all times are shown in UTC. Dates without a year get the latest year that is not in the future of the file's modification time.
- Several files are searched in the order given, not merged by time.
- The index is held in memory while running, roughly 16% of the log size in the run above. For gzip it also holds the recompressed contents.
- Lines and entries over 4 MiB, and entries over 5,000 lines, are split.
- If a file is edited in the middle and also grows, the edit is noticed only when a search reads that part. Delete the index file to be certain.
- `follow` keeps its index in memory and may miss lines written just before a rotation. Continuation lines arriving more than about half a second late are not printed.
- UTF-16 logs and compression other than gzip are not supported. Text matching ignores case for ASCII letters only.
- Tested on Windows only.
