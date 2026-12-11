//! Workload → agent line protocol: `##NC {json}` on stdout (see the Python SDK).
//! Everything else on stdout/stderr is an ordinary log line.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const PREFIX: &str = "##NC ";
const MAX_LINE_BYTES: usize = 16 * 1024;

/// Bounds memory before a newline arrives. An oversized line stays ordinary output even
/// if its retained prefix happens to look like a protocol event.
#[derive(Default)]
pub(crate) struct LogLines {
    pending: Vec<u8>,
    truncated: bool,
}

impl LogLines {
    pub fn push(&mut self, bytes: &[u8], stderr: bool, mut emit: impl FnMut(TaskEvent)) {
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            let (part, ended) = match part.strip_suffix(b"\n") {
                Some(line) => (line, true),
                None => (part, false),
            };
            let kept = part.len().min(MAX_LINE_BYTES - self.pending.len());
            self.pending.extend_from_slice(&part[..kept]);
            self.truncated |= kept < part.len();
            if ended {
                emit(self.finish(stderr));
            }
        }
    }

    pub fn remaining(&mut self, stderr: bool) -> Option<TaskEvent> {
        (!self.pending.is_empty()).then(|| self.finish(stderr))
    }

    fn finish(&mut self, stderr: bool) -> TaskEvent {
        let line = String::from_utf8_lossy(&self.pending);
        let event = if self.truncated {
            TaskEvent::Output {
                stderr,
                line: truncate(line.into_owned(), 4096),
            }
        } else {
            parse_line(&line, stderr)
        };
        self.pending.clear();
        self.truncated = false;
        event
    }
}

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
    /// Experiment tracking: named numbers, optionally at a step (`ncompute.metric(loss=0.3,
    /// step=5)`). Names that are not plain and values that are not finite are dropped.
    Metric {
        values: BTreeMap<String, f64>,
        #[serde(default)]
        step: Option<u64>,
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
    if !stderr && let Some(json) = line.strip_prefix(PREFIX) {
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
            Ok(WorkloadEvent::Metric { values, step }) => {
                TaskEvent::Workload(WorkloadEvent::Metric {
                    values: values
                        .into_iter()
                        .filter(|(k, v)| v.is_finite() && nc_core::job::valid_metric_name(k))
                        .take(nc_core::job::MAX_METRICS_PER_EVENT)
                        .collect(),
                    step,
                })
            }
            Ok(ev) => TaskEvent::Workload(ev),
            Err(_) => TaskEvent::Malformed {
                line: truncate(line.to_string(), 512),
            },
        };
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
    fn metrics_keep_plain_names_and_finite_values() {
        let e = parse_line(
            r#"##NC {"event":"metric","t":1.0,"step":3,"values":{"loss":0.25,"val/acc":0.9,"bad name":1}}"#,
            false,
        );
        let TaskEvent::Workload(WorkloadEvent::Metric { values, step }) = e else {
            panic!("{e:?}");
        };
        assert_eq!(step, Some(3));
        assert_eq!(values.keys().collect::<Vec<_>>(), ["loss", "val/acc"]);
        // JSON has no NaN or infinity: such a line is not an event at all.
        assert!(matches!(
            parse_line(r#"##NC {"event":"metric","values":{"loss":NaN}}"#, false),
            TaskEvent::Malformed { .. }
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

    #[test]
    fn framer_bounds_incomplete_lines_and_preserves_the_next_event() {
        let mut lines = LogLines::default();
        let mut events = Vec::new();
        let event = br#"##NC {"event":"checkpoint_ready"}"#;
        lines.push(event, false, |e| events.push(e));
        for _ in 0..4 {
            lines.push(&[b' '; MAX_LINE_BYTES], false, |e| events.push(e));
        }
        assert!(events.is_empty());
        assert_eq!(lines.pending.len(), MAX_LINE_BYTES);
        lines.push(b"\n", false, |e| events.push(e));
        lines.push(event, false, |e| events.push(e));
        lines.push(b"\n", false, |e| events.push(e));
        assert!(matches!(events[0], TaskEvent::Output { stderr: false, .. }));
        assert!(matches!(
            events[1],
            TaskEvent::Workload(WorkloadEvent::CheckpointReady {})
        ));
    }
}
