//! Workload → agent line protocol: `##NC {json}` on stdout (see the Python SDK).
//! Everything else on stdout/stderr is an ordinary log line.

use serde::{Deserialize, Serialize};

pub const PREFIX: &str = "##NC ";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkloadEvent {
    Progress {
        fraction: f64,
        #[serde(default)]
        step: Option<u64>,
        #[serde(default)]
        message: Option<String>,
    },
    Log {
        message: String,
    },
    Result {
        path: String,
        #[serde(default)]
        bytes: Option<u64>,
    },
    /// Emitted after the workload renamed `/nc/ckpt/<seq>.tmp` → `/nc/ckpt/<seq>`.
    Checkpoint {
        seq: u64,
        #[serde(default)]
        step: Option<u64>,
        #[serde(default)]
        state_digest: Option<String>,
    },
    /// The workload installed its checkpoint handler; checkpoint requests are now safe.
    CheckpointReady {},
    /// Pre-warmed migration destination: set up and blocked in `restore()` until the agent
    /// provides the checkpoint.
    RestoreWaiting {},
    /// Emitted after restoring from a checkpoint, before resuming work.
    Restored {
        seq: u64,
        #[serde(default)]
        state_digest: Option<String>,
    },
}

/// What the executor surfaces to the agent for one container.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TaskEvent {
    Workload(WorkloadEvent),
    Output {
        stderr: bool,
        line: String,
    },
    /// A `##NC` line that failed to parse. Never trusted, only logged.
    Malformed {
        line: String,
    },
}

/// Parse one output line. Lines are untrusted workload output.
pub fn parse_line(line: &str, stderr: bool) -> TaskEvent {
    let line = line.trim_end_matches(['\r', '\n']);
    if !stderr {
        if let Some(json) = line.strip_prefix(PREFIX) {
            return match serde_json::from_str::<WorkloadEvent>(json) {
                Ok(WorkloadEvent::Progress {
                    fraction,
                    step,
                    message,
                }) => TaskEvent::Workload(WorkloadEvent::Progress {
                    fraction: fraction.clamp(0.0, 1.0),
                    step,
                    message: message.map(|m| truncate(m, 512)),
                }),
                Ok(ev) => TaskEvent::Workload(ev),
                Err(_) => TaskEvent::Malformed {
                    line: truncate(line.to_string(), 512),
                },
            };
        }
    }
    TaskEvent::Output {
        stderr,
        line: truncate(line.to_string(), 4096),
    }
}

fn truncate(mut s: String, max: usize) -> String {
    if s.len() > max {
        let mut cut = max;
        while !s.is_char_boundary(cut) {
            cut -= 1;
        }
        s.truncate(cut);
        s.push('…');
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sdk_events() {
        let e = parse_line(
            r#"##NC {"event":"progress","t":1.0,"fraction":1.7,"step":4,"message":"x"}"#,
            false,
        );
        assert_eq!(
            e,
            TaskEvent::Workload(WorkloadEvent::Progress {
                fraction: 1.0,
                step: Some(4),
                message: Some("x".into())
            })
        );
        let e = parse_line(r#"##NC {"event":"checkpoint","seq":3,"step":120}"#, false);
        assert!(matches!(
            e,
            TaskEvent::Workload(WorkloadEvent::Checkpoint {
                seq: 3,
                step: Some(120),
                ..
            })
        ));
    }

    #[test]
    fn untrusted_lines_are_contained() {
        assert!(matches!(
            parse_line("##NC {not json", false),
            TaskEvent::Malformed { .. }
        ));
        // Protocol lines on stderr are not trusted as events.
        assert!(matches!(
            parse_line(r#"##NC {"event":"log","message":"x"}"#, true),
            TaskEvent::Output { stderr: true, .. }
        ));
        let long = "é".repeat(5000);
        if let TaskEvent::Output { line, .. } = parse_line(&long, false) {
            assert!(line.len() <= 4096 + '…'.len_utf8());
        } else {
            panic!("expected output");
        }
    }
}
