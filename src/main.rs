use std::io::{self, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Args, Parser, Subcommand};
use loghollow::entry::{Dialect, parse};
use loghollow::error::Error;
use loghollow::level::{ALL_LEVELS, Level};
use loghollow::logfile::{Change, LogFile};
use loghollow::query::{Clock, Expr};
use loghollow::search::{self, Hit};
use loghollow::summary::{Patterns, histogram};
use loghollow::timestamp::format_micros;
use loghollow::visible;
use serde_json::{Map, Value, json};

#[derive(Parser)]
#[command(name = "loghollow", version, about = "Explore log files too big for an editor")]
struct Cli {
    #[arg(long, global = true, value_name = "DIR", help = "Folder for the search index")]
    cache_dir: Option<PathBuf>,
    #[arg(long, global = true, help = "Keep the index in memory only")]
    no_cache: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    #[command(about = "Print entries that match a query")]
    Search {
        #[command(flatten)]
        input: Input,
        #[arg(long, short = 'n', default_value_t = 100, help = "Most entries to print")]
        limit: usize,
        #[arg(long, help = "Print the last matches instead of the first")]
        tail: bool,
        #[arg(long, conflicts_with = "json", help = "Print only the number of matches")]
        count: bool,
        #[arg(long, requires = "count", help = "Count by reading every entry, without an index")]
        scan: bool,
        #[arg(long, help = "Print one JSON object per entry")]
        json: bool,
    },
    #[command(about = "Describe files: format, size, entries, levels and time range")]
    Stats {
        #[arg(required = true)]
        files: Vec<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Count matches over time")]
    Histogram {
        #[command(flatten)]
        input: Input,
        #[arg(long, default_value_t = 24, value_parser = clap::value_parser!(u16).range(2..=1000))]
        buckets: u16,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Group matches whose messages differ only in values")]
    Patterns {
        #[command(flatten)]
        input: Input,
        #[arg(long, short = 'n', default_value_t = 20)]
        limit: usize,
        #[arg(long)]
        json: bool,
    },
    #[command(about = "Print new matching entries as they are written")]
    Follow {
        query: String,
        file: PathBuf,
        #[arg(long, help = "Print existing matches first")]
        from_start: bool,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Args)]
struct Input {
    #[arg(help = "Query such as 'level>=error path:/api/*'; use '' for everything")]
    query: String,
    #[arg(required = true)]
    files: Vec<PathBuf>,
}

enum Failure {
    Log(Error),
    Text(String),
    Output(io::Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Failure::Log(error)
    }
}

impl From<io::Error> for Failure {
    fn from(error: io::Error) -> Self {
        Failure::Output(error)
    }
}

type Outcome<T> = Result<T, Failure>;

fn main() -> ExitCode {
    let mut out = BufWriter::new(io::stdout().lock());
    let outcome = run(Cli::parse(), &mut out).and_then(|found| {
        out.flush()?;
        Ok(found)
    });
    let message = match outcome {
        Ok(true) => return ExitCode::SUCCESS,
        Ok(false) => return ExitCode::from(1),
        Err(Failure::Output(error)) if error.kind() == io::ErrorKind::BrokenPipe => {
            return ExitCode::SUCCESS;
        }
        Err(Failure::Output(error)) => format!("cannot write the output: {error}"),
        Err(Failure::Log(error)) => visible::for_terminal(&error.to_string()),
        Err(Failure::Text(message)) => message,
    };
    let _ = writeln!(io::stderr(), "loghollow: {message}");
    ExitCode::from(2)
}

fn run(cli: Cli, out: &mut impl Write) -> Outcome<bool> {
    let cache = match (cli.no_cache, cli.cache_dir) {
        (true, _) => None,
        (false, Some(dir)) => Some(dir),
        (false, None) => dirs::cache_dir().map(|dir| dir.join("loghollow")),
    };
    let open = |files: &[PathBuf]| open_all(files, cache.as_deref());
    match cli.command {
        Command::Search { input, scan: true, .. } => scan(&input, out),
        Command::Search { input, limit, tail, count, json, .. } => {
            let mut logs = open(&input.files)?;
            let expr = parse_query(&input.query, &logs)?;
            let found = find_all(&mut logs, &expr)?;
            let total: usize = found.iter().map(Vec::len).sum();
            if count {
                writeln!(out, "{total}")?;
                return Ok(total > 0);
            }
            let several = logs.len() > 1;
            let mut skip = if tail { total.saturating_sub(limit) } else { 0 };
            let mut left = limit;
            for (log, hits) in logs.iter().zip(&found) {
                let skipped = skip.min(hits.len());
                skip -= skipped;
                let hits = &hits[skipped..];
                let shown = &hits[..left.min(hits.len())];
                left -= shown.len();
                print_hits(log, shown, several, json, out)?;
            }
            Ok(total > 0)
        }
        Command::Stats { files, json } => {
            for log in open(&files)? {
                print_stats(&log, json, out)?;
            }
            Ok(true)
        }
        Command::Histogram { input, buckets, json } => {
            let mut logs = open(&input.files)?;
            let expr = parse_query(&input.query, &logs)?;
            let hits: Vec<Hit> = find_all(&mut logs, &expr)?.into_iter().flatten().collect();
            print_histogram(&hits, usize::from(buckets), json, out)?;
            Ok(!hits.is_empty())
        }
        Command::Patterns { input, limit, json } => {
            let mut logs = open(&input.files)?;
            let expr = parse_query(&input.query, &logs)?;
            let found = find_all(&mut logs, &expr)?;
            let mut patterns = Patterns::default();
            for (log, hits) in logs.iter().zip(&found) {
                search::read_entries::<Error>(log, hits, |hit, text| {
                    patterns.add(&parse(text, log.dialect).message, hit);
                    Ok(())
                })?;
            }
            print_patterns(patterns, limit, json, out)?;
            Ok(found.iter().any(|hits| !hits.is_empty()))
        }
        Command::Follow { query, file, from_start, json } => {
            follow(&query, &file, from_start, json, out)
        }
    }
}

fn open_all(files: &[PathBuf], cache: Option<&std::path::Path>) -> Outcome<Vec<LogFile>> {
    let mut logs = Vec::with_capacity(files.len());
    for path in files {
        let log = LogFile::open(path, cache)?;
        for warning in &log.warnings {
            let line = visible::for_terminal(&format!("{}: {warning}", log.name()));
            let _ = writeln!(io::stderr(), "loghollow: {line}");
        }
        logs.push(log);
    }
    Ok(logs)
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_micros() as i64)
}

fn parse_with(query: &str, end: Option<i64>) -> Outcome<Expr> {
    Expr::parse(query, Clock { now: now(), end })
        .map_err(|error| Failure::Text(format!("{}\n{}", error.message, error.pointer(query))))
}

fn parse_query(query: &str, logs: &[LogFile]) -> Outcome<Expr> {
    let end = logs.iter().filter_map(LogFile::time_range).map(|(_, last)| last).max();
    parse_with(query, end)
}

fn find_all(logs: &mut [LogFile], expr: &Expr) -> Outcome<Vec<Vec<Hit>>> {
    logs.iter_mut()
        .map(|log| match search::search(log, expr, 0) {
            Err(Error::Changed(_)) => {
                log.rebuild()?;
                Ok(search::search(log, expr, 0)?.hits)
            }
            other => Ok(other?.hits),
        })
        .collect()
}

fn scan(input: &Input, out: &mut impl Write) -> Outcome<bool> {
    let expr = parse_with(&input.query, None)?;
    let mut total = 0;
    for path in &input.files {
        total += search::full_scan(path, &expr)?.len();
    }
    writeln!(out, "{total}")?;
    Ok(total > 0)
}

fn print_hits(
    log: &LogFile,
    hits: &[Hit],
    with_name: bool,
    json: bool,
    out: &mut impl Write,
) -> Outcome<()> {
    let name = log.name();
    search::read_entries(log, hits, |hit, text| {
        if json {
            write_json(&entry_json(&name, hit, text, log.dialect), out)
        } else {
            let prefix = if with_name { format!("{name}:") } else { String::new() };
            print_row(&prefix, hit, text, log.dialect, out)
        }
    })
}

fn write_json(value: &Value, out: &mut impl Write) -> Outcome<()> {
    writeln!(out, "{}", visible::for_json(&value.to_string()))?;
    Ok(())
}

fn entry_json(name: &str, hit: &Hit, text: &str, dialect: Dialect) -> Value {
    let parsed = parse(text, dialect);
    let fields: Map<String, Value> =
        parsed.fields.iter().map(|(key, value)| (key.to_string(), json!(value))).collect();
    json!({
        "file": name,
        "line": hit.line,
        "time": hit.time.map(format_micros),
        "level": hit.level,
        "message": parsed.message,
        "fields": fields,
        "raw": text,
    })
}

fn print_row(
    prefix: &str,
    hit: &Hit,
    text: &str,
    dialect: Dialect,
    out: &mut impl Write,
) -> Outcome<()> {
    let time = hit.time.map_or_else(|| "-".to_owned(), format_micros);
    let level = if hit.level == Level::None { "-" } else { hit.level.name() };
    let message = visible::for_terminal(&parse(text, dialect).message);
    let prefix = visible::for_terminal(prefix);
    writeln!(out, "{prefix}{:<7} {time:<24} {level:<5} {message}", hit.line)?;
    for line in text.lines().skip(1) {
        writeln!(out, "        | {}", visible::for_terminal(line))?;
    }
    Ok(())
}

fn print_stats(log: &LogFile, json: bool, out: &mut impl Write) -> Outcome<()> {
    let hits = search::search(log, &Expr::All, 0)?.hits;
    let count = |level: Level| hits.iter().filter(|hit| hit.level == level).count();
    let levels: Vec<(&str, usize)> =
        ALL_LEVELS.iter().map(|level| (level.name(), count(*level))).filter(|l| l.1 > 0).collect();
    let range = log.time_range().map(|(first, last)| (format_micros(first), format_micros(last)));
    if json {
        let levels: Map<String, Value> =
            levels.iter().map(|(name, total)| (name.to_string(), json!(total))).collect();
        let value = json!({
            "file": log.name(), "format": log.dialect.format, "gzip": log.gzip,
            "bytes": log.unpacked_size(), "lines": log.lines(), "entries": log.entries(),
            "blocks": log.blocks.len(), "index_bytes": log.index_size(), "levels": levels,
            "first_time": range.as_ref().map(|r| &r.0), "last_time": range.as_ref().map(|r| &r.1),
        });
        return write_json(&value, out);
    }
    let packed = if log.gzip { " (gzip)" } else { "" };
    writeln!(out, "{}", visible::for_terminal(&log.name()))?;
    writeln!(out, "  format   {}{packed}", log.dialect.format.name())?;
    writeln!(out, "  bytes    {}", log.unpacked_size())?;
    writeln!(out, "  entries  {} in {} blocks", log.entries(), log.blocks.len())?;
    writeln!(out, "  index    {} bytes", log.index_size())?;
    if let Some((first, last)) = range {
        writeln!(out, "  time     {first} to {last}")?;
    }
    let shown: Vec<String> = levels.iter().map(|(name, total)| format!("{name} {total}")).collect();
    writeln!(out, "  levels   {}", shown.join(", "))?;
    Ok(())
}

fn print_histogram(hits: &[Hit], wanted: usize, json: bool, out: &mut impl Write) -> Outcome<()> {
    let made = histogram(hits, wanted);
    let total = |counts: &[u64]| counts.iter().sum::<u64>();
    if json {
        for (start, counts) in &made.buckets {
            let levels: Map<String, Value> = ALL_LEVELS
                .iter()
                .zip(counts)
                .filter(|(_, count)| **count > 0)
                .map(|(level, count)| (level.name().to_owned(), json!(count)))
                .collect();
            let row = json!({
                "start": format_micros(*start), "seconds": made.step as f64 / 1e6,
                "count": total(counts), "levels": levels,
            });
            write_json(&row, out)?;
        }
        return Ok(());
    }
    let largest = made.buckets.iter().map(|(_, counts)| total(counts)).max().unwrap_or(0).max(1);
    for (start, counts) in &made.buckets {
        let count = total(counts);
        let bar = "#".repeat((count * 40).div_ceil(largest) as usize);
        let serious = counts[Level::Error as usize] + counts[Level::Fatal as usize];
        writeln!(out, "{}  {count:>9}  {serious:>7} errors  {bar}", format_micros(*start))?;
    }
    if made.undated > 0 {
        writeln!(out, "{} entries have no time", made.undated)?;
    }
    Ok(())
}

fn print_patterns(
    patterns: Patterns,
    limit: usize,
    json: bool,
    out: &mut impl Write,
) -> Outcome<()> {
    let skipped = patterns.skipped;
    for found in patterns.ranked().into_iter().take(limit) {
        if json {
            let row = json!({
                "count": found.count, "level": found.level, "pattern": found.template,
                "first_line": found.first_line,
            });
            write_json(&row, out)?;
        } else {
            let shown = visible::for_terminal(&found.template);
            writeln!(out, "{:>9}  {:<5}  {shown}", found.count, found.level.name())?;
        }
    }
    if skipped > 0 {
        let _ = writeln!(
            io::stderr(),
            "loghollow: {skipped} entries had too many distinct patterns to group"
        );
    }
    Ok(())
}

fn follow(
    query: &str,
    file: &std::path::Path,
    from_start: bool,
    json: bool,
    out: &mut impl Write,
) -> Outcome<bool> {
    let mut log = LogFile::open(file, None)?;
    let mut printed = if from_start { 0 } else { log.entries() };
    let expr = parse_with(query, log.time_range().map(|range| range.1))?;
    let mut quiet = true;
    loop {
        let settled = quiet && log.ends_with_newline().unwrap_or(false);
        let ready = if settled { log.entries() } else { log.entries().saturating_sub(1) };
        if ready > printed {
            match new_hits(&log, &expr, printed, ready) {
                Ok(hits) => print_hits(&log, &hits, false, json, out)?,
                Err(Error::Changed(_)) => log.rebuild()?,
                Err(error) => return Err(error.into()),
            }
            out.flush()?;
            printed = ready;
        }
        std::thread::sleep(Duration::from_millis(250));
        match log.refresh() {
            Ok(change) => {
                quiet = change == Change::Unchanged;
                if change == Change::Rebuilt {
                    printed = 0;
                }
            }
            Err(Error::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
}

fn new_hits(log: &LogFile, expr: &Expr, from: u32, to: u32) -> Result<Vec<Hit>, Error> {
    let first_block = log.blocks.partition_point(|b| b.first_entry + b.meta.entries <= from);
    let mut hits = search::search(log, expr, first_block)?.hits;
    hits.retain(|hit| (from..to).contains(&hit.entry));
    Ok(hits)
}
