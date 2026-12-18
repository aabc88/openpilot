use super::{
    context::{Context, Reply},
    runner::Failure,
};
use crate::Value;

pub(super) async fn run(context: &Context, body: &Value) -> Result<Reply, Failure> {
    let count = if body.get("count").truth() {
        body.get("count").int().map_err(crate::Error::from)?
    } else {
        20.into()
    }
    .min(50.into());
    context.progress("git log", 1, 1)?;
    let log = context
        .git(&["log", "--oneline", &format!("-{count}")], 30, false)
        .await?;
    let head = context
        .git(&["rev-parse", "--short", "HEAD"], 10, false)
        .await?;
    if !log.output.is_empty() {
        context.append(&log.output)?;
    }
    let commits: Vec<_> = log
        .output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (hash, message) = line.split_once(' ').unwrap_or((line, ""));
            Value::object([
                ("hash", Value::text(hash)),
                ("message", Value::text(message)),
            ])
        })
        .collect();
    Ok(Reply::ok(Value::object([
        ("ok", Value::Bool(log.code == 0)),
        (
            "summary_vars",
            Value::object([("count", Value::integer(commits.len()))]),
        ),
        ("commits", Value::Array(commits)),
        (
            "current_commit",
            Value::text(if head.code == 0 {
                head.output.trim()
            } else {
                ""
            }),
        ),
        ("out", Value::text(&log.output)),
        ("summary_key", Value::text("git_result_log_done")),
    ])))
}

// Only show details for an exact short hash in the visible history page.
// The request must never become a Git revision or command argument.
const HISTORY: &[&str] = &[
    "git",
    "log",
    "--no-color",
    "--no-show-signature",
    "-z",
    "--format=%h%x00%cs%x00%s%x00%b",
    "--max-count=20",
    "--skip=0",
    "HEAD",
    "--",
];

pub(super) async fn history_commit(context: &Context, hash: &str) -> Option<Value> {
    let args = HISTORY
        .iter()
        .map(|arg| (*arg).to_owned())
        .collect::<Vec<_>>();
    let result = context
        .bounded(&args, crate::git_status::GIT_TIMEOUT.as_secs())
        .await
        .ok()?;
    if result.code != 0 {
        return None;
    }
    find_commit(&result.streams?.0, hash)
}

fn find_commit(log: &str, hash: &str) -> Option<Value> {
    let mut fields = log.split('\0');
    for _ in 0..20 {
        let (id, date, subject, body) = (
            fields.next()?,
            fields.next()?,
            fields.next()?,
            fields.next()?,
        );
        if id == hash {
            return Some(Value::object([
                ("hash", Value::text(id)),
                ("date", Value::text(date)),
                ("subject", Value::text(subject)),
                (
                    "body",
                    Value::text(body.trim_matches(super::text::whitespace)),
                ),
            ]));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_only_matches_an_exact_short_hash_on_the_visible_page() {
        let path = "/api/tools/git_commit/";
        for id in ["abcd", "3ea61ac", &"f".repeat(40)] {
            assert!(super::super::http::matches(&format!("{path}{id}")));
        }
        for id in [
            "",
            "abc",
            "ABCD",
            "012g",
            "HEAD",
            "abcd/ef",
            &"f".repeat(41),
        ] {
            assert!(!super::super::http::matches(&format!("{path}{id}")));
        }

        let one = "1122334\0day\0first\0\0";
        let two = "aa11223\0date\0둘째\0  line\t1\nline 2\n\0";
        let log = one.repeat(19) + two;
        let entry = find_commit(&log, "aa11223").unwrap();
        assert!(entry.get("hash").text_eq("aa11223"));
        assert!(entry.get("date").text_eq("date"));
        assert!(entry.get("subject").text_eq("둘째"));
        assert!(entry.get("body").text_eq("line\t1\nline 2"));
        assert!(find_commit(&log, "1122334")
            .unwrap()
            .get("body")
            .text_eq(""));
        assert!(find_commit(&log, "aa11").is_none());
        assert!(find_commit(&(one.repeat(20) + two), "aa11223").is_none());
        assert!(find_commit("aa11223\0date\0incomplete", "aa11223").is_none());
    }
}
