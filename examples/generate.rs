use std::fs::File;
use std::io::{BufWriter, Write};

const USAGE: &str = "usage: generate <json|logfmt|access|text> <entries> <seed> <output>";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [format, entries, seed, output] = args.as_slice() else { return Err(USAGE.into()) };
    let mut rng = fastrand::Rng::with_seed(seed.parse()?);
    let mut out = BufWriter::new(File::create_new(output)?);
    let mut millis = 1_767_225_600_000_i64;
    for _ in 0..entries.parse::<u64>()? {
        millis += rng.i64(1..400);
        let time = loghollow::timestamp::format_micros(millis * 1000);
        let level = rng.choice(["info", "info", "info", "debug", "warn", "error"]).ok_or(USAGE)?;
        let action =
            rng.choice(["loaded cart", "saved order", "sent mail", "read cache"]).ok_or(USAGE)?;
        let (user, took, request) = (rng.u32(1..5000), rng.u32(1..900), rng.u64(..));
        match format.as_str() {
            "json" => writeln!(
                out,
                r#"{{"time":"{time}","level":"{level}","msg":"{action} for user {user}","took_ms":{took},"request":"{request:016x}"}}"#
            )?,
            "logfmt" => writeln!(
                out,
                r#"time={time} level={level} msg="{action} for user {user}" took_ms={took} request={request:016x}"#
            )?,
            "access" => {
                let status = rng.choice([200, 200, 200, 304, 404, 500]).ok_or(USAGE)?;
                let clock = &time[11..19];
                let (year, month, day) = (&time[..4], &time[5..7], &time[8..10]);
                let names = [
                    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov",
                    "Dec",
                ];
                let month = names[month.parse::<usize>()? - 1];
                writeln!(
                    out,
                    r#"192.0.2.{} - - [{day}/{month}/{year}:{clock} +0000] "GET /api/items/{user} HTTP/1.1" {status} {took} "-" "sample/1.0""#,
                    user % 250
                )?;
            }
            "text" => {
                writeln!(
                    out,
                    "{} [worker-{}] {} {action} for user {user} request={request:016x}",
                    time.replace('T', " ").replace('Z', ""),
                    user % 8,
                    level.to_uppercase()
                )?;
                if level == "error" && took % 3 == 0 {
                    writeln!(
                        out,
                        "java.lang.IllegalStateException: step {took}\n\tat shop.Cart.load(Cart.java:{took})\n\tat shop.Main.run(Main.java:12)"
                    )?;
                }
            }
            _ => return Err(USAGE.into()),
        }
    }
    out.flush()?;
    Ok(())
}
