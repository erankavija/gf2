//! Canonical child-v2 request and result framing, and the fresh libtest child
//! that speaks it.

use serde::de::DeserializeOwned;
use serde::Serialize;
use std::io::{self, Read, Write};
use std::process::{Command, Stdio};

/// Environment variable guarding entry into a fresh calibration child.
pub const FRESH_CASE_VAR: &str = "GF2_TUNING_FRESH_CASE";
/// Value of [`FRESH_CASE_VAR`] that admits a fresh child.
pub const FRESH_CASE_VALUE: &str = "child-v2";
/// Prefix of the one canonical result line emitted by a child.
pub const FRESH_RESULT_PREFIX: &str = "GF2_TUNING_RESULT=";

/// Serializes a request as compact canonical JSON.
///
/// Campaign wire types should use `#[serde(deny_unknown_fields)]`; decoding
/// below then rejects unknown fields as well as noncanonical spellings.
pub fn encode_case<T: Serialize>(case: &T) -> Result<String, String> {
    serde_json::to_string(case).map_err(|error| format!("cannot encode fresh tuning case: {error}"))
}

/// Decodes exactly one compact canonical JSON request.
pub fn decode_case<T>(input: &str) -> Result<T, String>
where
    T: DeserializeOwned + Serialize,
{
    decode_canonical(input, "fresh tuning stdin")
}

/// Reads and decodes a guarded fresh-child request.
pub fn read_guarded_case<T>(sentinel: Option<&str>, mut reader: impl Read) -> Result<T, String>
where
    T: DeserializeOwned + Serialize,
{
    match sentinel {
        Some(FRESH_CASE_VALUE) => {}
        Some(value) => return Err(format!("invalid fresh tuning sentinel {value:?}")),
        None => return Err("fresh tuning child sentinel is absent".to_owned()),
    }
    let mut input = String::new();
    reader
        .read_to_string(&mut input)
        .map_err(|error| format!("cannot read fresh tuning stdin: {error}"))?;
    decode_case(&input)
}

/// Encodes the one canonical result line expected on child stdout.
pub fn encode_result_line<T: Serialize>(report: &T) -> Result<String, String> {
    let payload = serde_json::to_string(report)
        .map_err(|error| format!("cannot encode fresh tuning result: {error}"))?;
    Ok(format!("{FRESH_RESULT_PREFIX}{payload}"))
}

/// Writes the one canonical result line and flushes it.
pub fn write_result_line<T: Serialize>(mut writer: impl Write, report: &T) -> io::Result<()> {
    let line = encode_result_line(report).map_err(io::Error::other)?;
    writer.write_all(line.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

/// Parses exactly one canonical result line.
///
/// Missing, duplicate, unprefixed, non-UTF-8 (at the caller's byte boundary),
/// noncanonical, and schema-invalid results all fail closed.
pub fn parse_result<T>(text: &str) -> Result<T, String>
where
    T: DeserializeOwned + Serialize,
{
    let lines: Vec<_> = text.lines().collect();
    let [line] = lines.as_slice() else {
        return Err(format!(
            "the child emitted {} lines rather than one structured result",
            lines.len()
        ));
    };
    let payload = line
        .strip_prefix(FRESH_RESULT_PREFIX)
        .ok_or("the child result lacks the GF2_TUNING_RESULT= prefix")?;
    decode_canonical(payload, "child result")
}

/// Retains only protocol lines from libtest output without weakening the
/// exact-one-result parser. With one test thread libtest writes
/// `test NAME ... ` without a newline, so that prefix is stripped. A line with
/// the result prefix behind other text is kept, for the parser to refuse.
pub fn retain_libtest_result_lines(stdout: &str) -> String {
    stdout
        .lines()
        .map(|line| {
            line.strip_prefix("test ")
                .and_then(|progress| progress.split_once(" ... "))
                .map_or(line, |(_, printed)| printed)
        })
        .filter(|line| line.contains(FRESH_RESULT_PREFIX))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Runs one libtest test of the current executable in a fresh process, so it
/// starts with none of the caller's process-wide state: `case` goes to its
/// standard input and its one result line comes back.
///
/// The child is the `#[test]` called `name` in `module` (the `module_path!()`
/// of its definition), which reads the case with [`child_case`] and answers
/// with [`write_result_line`]. `env` is set after the sentinel.
///
/// # Errors
///
/// Fails when the child cannot run, exits unsuccessfully, or emits anything but
/// exactly one canonical result.
pub fn run_libtest_child<C, R>(
    module: &str,
    name: &str,
    case: &C,
    env: &[(&str, String)],
) -> Result<R, String>
where
    C: Serialize,
    R: DeserializeOwned + Serialize,
{
    let test = match module.split_once("::") {
        Some((_, path)) => format!("{path}::{name}"),
        None => name.to_owned(),
    };
    let executable =
        std::env::current_exe().map_err(|error| format!("test binary has no path: {error}"))?;
    let mut child = Command::new(&executable)
        .args(["--exact", &test, "--nocapture"])
        .env(FRESH_CASE_VAR, FRESH_CASE_VALUE)
        .envs(env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot spawn {}: {error}", executable.display()))?;
    // A child that exits without reading breaks the pipe; its status says why.
    let written = child
        .stdin
        .take()
        .ok_or("fresh tuning child has no stdin")?
        .write_all(encode_case(case)?.as_bytes());
    let output = child
        .wait_with_output()
        .map_err(|error| format!("cannot wait for fresh tuning child: {error}"))?;
    let diagnostics = || {
        format!(
            "stdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    };
    if !output.status.success() {
        return Err(format!(
            "fresh tuning child {test} exited with {}\n{}",
            output.status,
            diagnostics()
        ));
    }
    written.map_err(|error| format!("cannot write fresh tuning case: {error}"))?;
    std::str::from_utf8(&output.stdout)
        .map_err(|error| format!("stdout is not UTF-8: {error}"))
        .and_then(|stdout| parse_result(&retain_libtest_result_lines(stdout)))
        .map_err(|error| format!("fresh tuning child {test}: {error}\n{}", diagnostics()))
}

/// Runs the body of the `#[test]` called `name` in `module` in a fresh child
/// whose environment adds `env`, such as one that hides a device.
///
/// Returns `true` in that child, which goes on to run the body, and `false` in
/// the caller once the child has passed.
///
/// # Errors
///
/// As [`run_libtest_child`] and [`child_case`].
pub fn in_libtest_child(module: &str, name: &str, env: &[(&str, String)]) -> Result<bool, String> {
    if child_case::<()>()?.is_some() {
        write_result_line(io::stdout(), &()).map_err(|error| error.to_string())?;
        return Ok(true);
    }
    run_libtest_child::<_, ()>(module, name, &(), env)?;
    Ok(false)
}

/// The case of the running test when [`run_libtest_child`] started it, and
/// `None` in an ordinary test run.
///
/// # Errors
///
/// Fails on a wrong sentinel and on input that is not exactly one canonical `T`.
pub fn child_case<T>() -> Result<Option<T>, String>
where
    T: DeserializeOwned + Serialize,
{
    std::env::var_os(FRESH_CASE_VAR)
        .map(|sentinel| read_guarded_case(sentinel.to_str(), io::stdin().lock()))
        .transpose()
}

fn decode_canonical<T>(input: &str, description: &str) -> Result<T, String>
where
    T: DeserializeOwned + Serialize,
{
    let value: T = serde_json::from_str(input)
        .map_err(|error| format!("{description} is not one valid value: {error}"))?;
    let canonical = serde_json::to_string(&value)
        .map_err(|error| format!("cannot re-encode {description}: {error}"))?;
    if input != canonical {
        return Err(format!("{description} is not canonical compact JSON"));
    }
    Ok(value)
}
