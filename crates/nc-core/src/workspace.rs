//! Portable project paths and desktop job plans.

use crate::JobId;
use crate::job::MAX_PARTITIONS;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

pub const MAX_FILES: usize = 512;
pub const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
pub const FILE_REQUEST_LIMIT: usize = 16 * 1024 * 1024;
const MAX_PLAN_BYTES: usize = 128 * 1024;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Project {
    /// Set by the control plane when a reviewed snapshot is submitted.
    pub snapshot: Option<JobId>,
    /// The project's entry script (`.py`, or `.js`/`.mjs`/`.cjs` for Node.js). Data-only
    /// projects use an inline script instead.
    pub entry: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BatchItem {
    File { path: String },
    Row { values: BTreeMap<String, String> },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobPlan {
    Batch {
        items: Vec<BatchItem>,
    },
    Sweep {
        parameters: BTreeMap<String, Vec<Value>>,
        /// Only these combinations (indices into the full grid, ascending), e.g. rerunning the
        /// trials that failed. Partition `i` runs combination `trials[i]`. Absent: all.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trials: Option<Vec<u32>>,
        /// Stop trials that fall behind on a metric, so waiting trials get their computers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_early: Option<crate::experiment::EarlyStop>,
    },
}

impl JobPlan {
    pub fn count(&self) -> Result<u32, String> {
        let limit = MAX_PARTITIONS as usize;
        let count = match self {
            Self::Batch { items } => {
                for item in items {
                    if let BatchItem::File { path } = item {
                        validate_path(path)?;
                    }
                }
                items.len()
            }
            Self::Sweep {
                parameters,
                trials,
                stop_early,
            } => {
                if let Some(rule) = stop_early {
                    rule.validate()?;
                }
                if parameters.is_empty() || parameters.len() > 16 {
                    return Err("A sweep needs 1–16 parameters.".into());
                }
                let mut count = 1usize;
                for (name, values) in parameters {
                    if name.is_empty()
                        || name.len() > 48
                        || !name.bytes().enumerate().all(|(i, c)| {
                            c.is_ascii_alphabetic() || c == b'_' || (i > 0 && c.is_ascii_digit())
                        })
                        || values.is_empty()
                        || values.iter().any(|v| v.is_array() || v.is_object())
                    {
                        return Err(format!(
                            "Invalid sweep parameter {name:?}. Use a name and scalar JSON values."
                        ));
                    }
                    count = count.saturating_mul(values.len());
                }
                match trials {
                    None => count,
                    Some(chosen) => {
                        if count > limit
                            || chosen.is_empty()
                            || !chosen.windows(2).all(|w| w[0] < w[1])
                            || chosen.iter().any(|&i| i as usize >= count)
                        {
                            return Err("Choose distinct trials of the sweep, in order.".into());
                        }
                        chosen.len()
                    }
                }
            }
        };
        if !(1..=limit).contains(&count) {
            return Err(format!("A job plan needs 1–{limit} items or trials."));
        }
        if serde_json::to_vec(self).map_err(|e| e.to_string())?.len() > MAX_PLAN_BYTES {
            return Err("The batch or sweep settings are larger than 128 KiB.".into());
        }
        Ok(count as u32)
    }

    /// Arguments and comparison labels use the same deterministic order.
    pub fn item(&self, partition: u32) -> Value {
        match self {
            Self::Batch { items } => items
                .get(partition as usize)
                .and_then(|item| serde_json::to_value(item).ok())
                .unwrap_or(Value::Null),
            Self::Sweep {
                parameters, trials, ..
            } => {
                let mut index = match trials {
                    Some(chosen) => match chosen.get(partition as usize) {
                        Some(&i) => i as usize,
                        None => return Value::Null,
                    },
                    None => partition as usize,
                };
                let mut values = serde_json::Map::new();
                for (key, options) in parameters.iter().rev() {
                    if options.is_empty() {
                        return Value::Null;
                    }
                    values.insert(key.clone(), options[index % options.len()].clone());
                    index /= options.len();
                }
                Value::Object(values)
            }
        }
    }

    pub fn environment(&self) -> &'static str {
        match self {
            Self::Batch { .. } => "NC_BATCH_ITEM",
            Self::Sweep { .. } => "NC_PARAMETERS",
        }
    }
}

/// Job paths must work on both the Windows workspace and the Linux worker.
pub fn validate_path(path: &str) -> Result<(), String> {
    let valid = !path.is_empty()
        && path.len() <= 240
        && path.split('/').all(|part| {
            let stem = part
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            let port = stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"));
            !part.is_empty()
                && !part.ends_with([' ', '.'])
                && !part.chars().any(|c| {
                    c.is_control() || matches!(c, '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
                })
                && !matches!(
                    stem.as_str(),
                    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
                )
                && !port.is_some_and(|n| {
                    matches!(
                        n,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
        });
    if valid {
        Ok(())
    } else {
        Err(format!("Invalid project file path {path:?}."))
    }
}

pub fn validate_paths<'a>(paths: impl IntoIterator<Item = &'a str>) -> Result<(), String> {
    let mut files = HashSet::new();
    let mut directories = HashSet::new();
    for path in paths {
        validate_path(path)?;
        let key = path.to_lowercase();
        if directories.contains(&key) || !files.insert(key.clone()) {
            return Err(format!("Conflicting file or directory path {path:?}."));
        }
        for (i, _) in key.match_indices('/') {
            if files.contains(&key[..i]) {
                return Err(format!("Conflicting file or directory path {path:?}."));
            }
            directories.insert(key[..i].to_owned());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn project_paths_are_portable_and_nonconflicting() {
        for path in [
            "../secret",
            "/absolute",
            "a//b",
            "C:drive",
            "a\\b",
            "aux.txt",
            "a/CONIN$",
            "dir.",
        ] {
            assert!(validate_path(path).is_err(), "{path}");
        }
        assert!(validate_paths(["src/main.py", "assets/hello world.txt"]).is_ok());
        assert!(validate_paths(["Data", "data/image.png"]).is_err());
        assert!(validate_paths(["data/image.png", "Data"]).is_err());
        assert!(validate_paths(["src/main.py", "SRC/MAIN.PY"]).is_err());
    }

    #[test]
    fn sweep_order_matches_parameter_keys_and_supports_one_trial() {
        let plan = JobPlan::Sweep {
            parameters: BTreeMap::from([
                ("rate".into(), vec![json!(0.1), json!(0.2)]),
                ("batch".into(), vec![json!(4), json!(8)]),
            ]),
            trials: None,
            stop_early: None,
        };
        assert_eq!(plan.count(), Ok(4));
        assert_eq!(plan.item(0), json!({ "batch": 4, "rate": 0.1 }));
        assert_eq!(plan.item(1), json!({ "batch": 4, "rate": 0.2 }));
        assert_eq!(plan.item(2), json!({ "batch": 8, "rate": 0.1 }));
        let single = JobPlan::Sweep {
            parameters: BTreeMap::from([("n".into(), vec![json!(1)])]),
            trials: None,
            stop_early: None,
        };
        assert_eq!(single.count(), Ok(1));
        assert_eq!(single.item(0), json!({ "n": 1 }));
    }

    #[test]
    fn a_sweep_can_rerun_chosen_trials_only() {
        let parameters = BTreeMap::from([
            ("rate".into(), vec![json!(0.1), json!(0.2)]),
            ("batch".into(), vec![json!(4), json!(8)]),
        ]);
        let plan = JobPlan::Sweep {
            parameters: parameters.clone(),
            trials: Some(vec![1, 3]),
            stop_early: None,
        };
        assert_eq!(plan.count(), Ok(2));
        assert_eq!(plan.item(0), json!({ "batch": 4, "rate": 0.2 }));
        assert_eq!(plan.item(1), json!({ "batch": 8, "rate": 0.2 }));
        assert_eq!(plan.item(2), Value::Null);
        for bad in [vec![], vec![3, 1], vec![1, 1], vec![4]] {
            let plan = JobPlan::Sweep {
                parameters: parameters.clone(),
                trials: Some(bad.clone()),
                stop_early: None,
            };
            assert!(plan.count().is_err(), "{bad:?}");
        }
        // Older clients send no `trials`; it is not written back either.
        let parsed: JobPlan =
            serde_json::from_value(json!({ "kind": "sweep", "parameters": { "n": [1, 2] } }))
                .unwrap();
        assert_eq!(parsed.count(), Ok(2));
        assert!(!serde_json::to_string(&parsed).unwrap().contains("trials"));
    }
}
