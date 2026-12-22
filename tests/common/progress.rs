//! Progress notifications of tool calls, read with their arrival times

use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use super::{ANSWER_BOUND, Mcp, ToolResult};

/// Least time between two timed notifications of one call (the server's)
pub const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// Read on after the last answer, so a late notification is seen
pub const AFTER_ANSWER: Duration = Duration::from_millis(600);

/// One `notifications/progress` as the client saw it
#[derive(Debug, Clone)]
pub struct Note {
    /// Time since the calls were sent
    pub at: Duration,
    pub token: Value,
    pub progress: u64,
    pub total: Option<u64>,
    pub message: String,
}

/// One call sent with a progress token, its notes and its answer
#[derive(Debug)]
pub struct Progressed {
    pub result: ToolResult,
    /// Time from send to the answer
    pub took: Duration,
    /// Notes with this call's token before its answer
    pub notes: Vec<Note>,
    /// Notes with this call's token after its answer
    pub late: Vec<Note>,
}

/// Whole count of a JSON number, panics on a fraction
fn count(value: &Value, line: &str) -> u64 {
    let number = value
        .as_f64()
        .unwrap_or_else(|| panic!("not a number: {line}"));
    assert!(
        number >= 0.0 && number.fract() == 0.0,
        "not a whole count: {line}"
    );
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "checked whole and not negative above"
    )]
    let whole = number as u64;
    whole
}

impl Mcp {
    /// Send each (tool, arguments, token) at once, a null token sends none,
    /// read every line until all answer and the quiet time after
    ///
    ///   return: one entry per call, in order, and every progress note seen
    pub async fn progressed(
        &mut self,
        calls: &[(&str, Value, Value)],
    ) -> (Vec<Progressed>, Vec<Note>) {
        let start = Instant::now();
        let mut ids = Vec::new();
        for (name, arguments, token) in calls {
            let mut params = json!({"name": name, "arguments": arguments});
            if !token.is_null() {
                params["_meta"] = json!({"progressToken": token});
            }
            ids.push(self.send_request("tools/call", params).await);
        }
        let mut answers: Vec<Option<(Value, Duration)>> = vec![None; ids.len()];
        let mut notes = Vec::new();
        let mut quiet_from = None;
        loop {
            let bound = match quiet_from {
                Some(from) => {
                    let left = AFTER_ANSWER.saturating_sub(Instant::now() - from);
                    if left.is_zero() {
                        break;
                    }
                    left
                }
                None => ANSWER_BOUND,
            };
            let Ok(line) = tokio::time::timeout(bound, self.lines.recv()).await else {
                assert!(quiet_from.is_some(), "no answer in {ANSWER_BOUND:?}");
                break;
            };
            let line = line.expect("opi-mcp closed stdout");
            let at = start.elapsed();
            let message: Value = serde_json::from_str(&line)
                .unwrap_or_else(|error| panic!("stdout line is not JSON ({error}): {line}"));
            if message["method"] == "notifications/progress" {
                let params = &message["params"];
                notes.push(Note {
                    at,
                    token: params["progressToken"].clone(),
                    progress: count(&params["progress"], &line),
                    total: params.get("total").map(|total| count(total, &line)),
                    message: params["message"].as_str().unwrap_or_default().to_owned(),
                });
            } else if let Some(at_call) = ids.iter().position(|id| message["id"] == json!(id)) {
                answers[at_call] = Some((message, at));
                if answers.iter().all(Option::is_some) {
                    quiet_from = Some(Instant::now());
                }
            } else if message.get("id").is_some() {
                self.held.push(message);
            }
        }
        let progressed = calls
            .iter()
            .zip(answers)
            .map(|((name, _, token), answer)| {
                let (response, took) = answer.unwrap();
                let result = response
                    .get("result")
                    .unwrap_or_else(|| panic!("{name} answered no result: {response}"));
                let (notes, late) = notes
                    .iter()
                    .filter(|note| !token.is_null() && note.token == *token)
                    .cloned()
                    .partition(|note| note.at <= took);
                Progressed {
                    result: ToolResult(result.clone()),
                    took,
                    notes,
                    late,
                }
            })
            .collect();
        (progressed, notes)
    }

    /// One call with the token, see `progressed`
    pub async fn progressed_one(
        &mut self,
        name: &str,
        arguments: Value,
        token: &str,
    ) -> Progressed {
        let (mut progressed, all) = self.progressed(&[(name, arguments, json!(token))]).await;
        let one = progressed.remove(0);
        assert_eq!(
            all.len(),
            one.notes.len() + one.late.len(),
            "a note with another token: {all:?}"
        );
        one
    }
}
