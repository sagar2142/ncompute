//! Packages a job needs (ADR-0029): Python requirements or a Node.js `package.json`.
//!
//! The control plane turns them into one environment per group, image and package list: a
//! job of the group installs them once (downloading only from PyPI or the npm registry) and
//! publishes the result as an object, which every job that lists the same packages gets
//! peer-to-peer and mounted read-only (`/nc/in/env` for Python, `/nc/in/node_modules` for
//! Node.js). Only packages from the public registries are accepted: no URLs, local paths,
//! other indexes or option lines.

use serde::{Deserialize, Serialize};

/// Most bytes of a requirements list or `package.json`.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Most bytes of a `package-lock.json`.
pub const MAX_LOCK_BYTES: usize = 1024 * 1024;
/// Most packages one environment lists.
pub const MAX_PACKAGES: usize = 200;
/// Where an environment is mounted under `/nc/in`, by kind.
pub const PYTHON_MOUNT: &str = "env";
pub const NODE_MOUNT: &str = "node_modules";
/// The object an installing job publishes: one archive, [`ENV_ARCHIVE`].
pub const ENV_OBJECT: &str = "env";
/// The installed packages as one file (ADR-0033): thousands of small files are slow to copy
/// between computers and through the engine's folder share.
pub const ENV_ARCHIVE: &str = "env.tar";
/// Part of an environment's key: environments in another format are installed again.
pub const ENV_FORMAT: &str = "tar-1";
/// The only hosts an installing job may reach when its computer allows package installs
/// but not general network access.
pub const PYTHON_REGISTRY_HOSTS: [&str; 2] = ["pypi.org", "files.pythonhosted.org"];
pub const NODE_REGISTRY_HOSTS: [&str; 1] = ["registry.npmjs.org"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentKind {
    Python,
    Node,
}

impl EnvironmentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Python => "python",
            Self::Node => "node",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "python" => Some(Self::Python),
            "node" => Some(Self::Node),
            _ => None,
        }
    }

    /// Where its environment is mounted under `/nc/in`.
    pub fn mount(self) -> &'static str {
        match self {
            Self::Python => PYTHON_MOUNT,
            Self::Node => NODE_MOUNT,
        }
    }

    pub fn registry_hosts(self) -> &'static [&'static str] {
        match self {
            Self::Python => &PYTHON_REGISTRY_HOSTS,
            Self::Node => &NODE_REGISTRY_HOSTS,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Python => "Python",
            Self::Node => "Node.js",
        }
    }
}

/// The packages a job lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Packages {
    pub kind: EnvironmentKind,
    /// Python: requirements, one per line (`requirements.txt`; `--hash=` options allowed).
    /// Node.js: the `package.json`.
    pub manifest: String,
    /// Node.js: `package-lock.json`, to install exactly the versions it records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lock: Option<String>,
}

impl Packages {
    /// The requirements in a canonical order (Python: one per line, comments and blank lines
    /// removed, continuation lines joined, sorted, duplicates dropped), or the `package.json`
    /// as given. Two jobs with the same canonical packages share an environment.
    pub fn canonical(&self) -> Result<String, String> {
        match self.kind {
            EnvironmentKind::Python => {
                let mut lines = python_requirements(&self.manifest)?;
                lines.sort();
                lines.dedup();
                Ok(lines.join("\n") + "\n")
            }
            EnvironmentKind::Node => {
                node_dependencies(&self.manifest)?;
                Ok(self.manifest.replace("\r\n", "\n"))
            }
        }
    }

    /// The lock file with Unix line endings (a Windows checkout gives the same environment).
    pub fn canonical_lock(&self) -> Option<String> {
        self.lock.as_ref().map(|l| l.replace("\r\n", "\n"))
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.manifest.len() > MAX_MANIFEST_BYTES {
            return Err(format!(
                "The package list is larger than {} KiB.",
                MAX_MANIFEST_BYTES / 1024
            ));
        }
        match self.kind {
            EnvironmentKind::Python => {
                if self.lock.is_some() {
                    return Err("A lock file is for Node.js packages; pin Python versions in the requirements (name==version).".into());
                }
                python_requirements(&self.manifest).map(|_| ())
            }
            EnvironmentKind::Node => {
                node_dependencies(&self.manifest)?;
                if let Some(lock) = &self.lock {
                    if lock.len() > MAX_LOCK_BYTES {
                        return Err(format!(
                            "package-lock.json is larger than {} MiB.",
                            MAX_LOCK_BYTES / 1024 / 1024
                        ));
                    }
                    let v: serde_json::Value = serde_json::from_str(lock)
                        .map_err(|e| format!("package-lock.json is not valid JSON: {e}"))?;
                    if v.get("lockfileVersion").is_none() {
                        return Err("package-lock.json has no lockfileVersion.".into());
                    }
                }
                Ok(())
            }
        }
    }

    /// Package names, for showing what an environment holds ("pandas, numpy").
    pub fn names(&self) -> Vec<String> {
        match self.kind {
            EnvironmentKind::Python => python_requirements(&self.manifest)
                .unwrap_or_default()
                .iter()
                .map(|r| {
                    let end = r
                        .find(|c: char| !(c.is_ascii_alphanumeric() || "._-".contains(c)))
                        .unwrap_or(r.len());
                    r[..end].to_string()
                })
                .collect(),
            EnvironmentKind::Node => node_dependencies(&self.manifest)
                .unwrap_or_default()
                .into_iter()
                .map(|(name, _)| name)
                .collect(),
        }
    }

    /// "pandas, numpy and 3 more"
    pub fn summary(&self) -> String {
        let names = self.names();
        match names.len() {
            0 => "no packages".into(),
            1..=3 => names.join(", "),
            n => format!("{} and {} more", names[..3].join(", "), n - 3),
        }
    }
}

/// The requirement lines of a requirements list, checked: only requirements from the
/// package index (name, extras, version specifiers, markers) with optional `--hash=` options.
pub fn python_requirements(text: &str) -> Result<Vec<String>, String> {
    let mut joined = Vec::new();
    let mut current = String::new();
    for raw in text.lines() {
        let line = strip_comment(raw);
        if let Some(head) = line.trim_end().strip_suffix('\\') {
            current.push_str(head);
            current.push(' ');
            continue;
        }
        current.push_str(line);
        let full = current.split_whitespace().collect::<Vec<_>>().join(" ");
        current.clear();
        if !full.is_empty() {
            joined.push(full);
        }
    }
    let full = current.split_whitespace().collect::<Vec<_>>().join(" ");
    if !full.is_empty() {
        joined.push(full);
    }
    if joined.is_empty() {
        return Err("List at least one package.".into());
    }
    if joined.len() > MAX_PACKAGES {
        return Err(format!("At most {MAX_PACKAGES} packages."));
    }
    let mut out = Vec::with_capacity(joined.len());
    for line in joined {
        // Trailing --hash options are allowed (pip-compile --generate-hashes).
        let (req, hashes) = match line.find(" --") {
            Some(i) => (line[..i].trim(), &line[i..]),
            None => (line.as_str(), ""),
        };
        for opt in hashes.split_whitespace() {
            let ok = opt.strip_prefix("--hash=").is_some_and(|h| {
                h.split_once(':').is_some_and(|(alg, hex)| {
                    ["sha256", "sha384", "sha512"].contains(&alg)
                        && !hex.is_empty()
                        && hex.bytes().all(|b| b.is_ascii_hexdigit())
                })
            });
            if !ok {
                return Err(format!(
                    "{opt:?}: only package names and versions from PyPI are allowed (and --hash=sha256:...)."
                ));
            }
        }
        if req.is_empty()
            || req.starts_with('-')
            || req.contains("://")
            || req.contains('@')
            || req.contains('\\')
            || req.starts_with(['.', '/', '~'])
            || !req.as_bytes()[0].is_ascii_alphanumeric()
        {
            return Err(format!(
                "{req:?}: only package names and versions from PyPI are allowed (no options, URLs or paths)."
            ));
        }
        let mut line = req.to_string();
        if !hashes.is_empty() {
            line.push_str(hashes);
        }
        out.push(line);
    }
    Ok(out)
}

fn strip_comment(line: &str) -> &str {
    if line.trim_start().starts_with('#') {
        return "";
    }
    match line.find(" #") {
        Some(i) => &line[..i],
        None => line,
    }
}

/// The `dependencies` of a `package.json`, checked: registry versions only (no URLs, Git,
/// file, link or workspace references).
pub fn node_dependencies(package_json: &str) -> Result<Vec<(String, String)>, String> {
    let v: serde_json::Value = serde_json::from_str(package_json)
        .map_err(|e| format!("package.json is not valid JSON: {e}"))?;
    let deps = v
        .get("dependencies")
        .and_then(|d| d.as_object())
        .ok_or("package.json has no dependencies to install.")?;
    if deps.is_empty() {
        return Err("package.json has no dependencies to install.".into());
    }
    if deps.len() > MAX_PACKAGES {
        return Err(format!("At most {MAX_PACKAGES} packages."));
    }
    let mut out = Vec::with_capacity(deps.len());
    for (name, version) in deps {
        let Some(version) = version.as_str() else {
            return Err(format!("{name}: the version must be a string."));
        };
        let valid_name = !name.is_empty()
            && name.len() <= 214
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-._~@/".contains(&b))
            && !name.starts_with(['.', '_'])
            && (name.matches('/').count() == usize::from(name.starts_with('@')));
        if !valid_name {
            return Err(format!("{name:?} is not an npm package name."));
        }
        if version.contains(':') || version.contains('/') || version.contains('\\') {
            return Err(format!(
                "{name}: {version:?} is not a version from the npm registry (no URLs, Git, file or workspace references)."
            ));
        }
        out.push((name.clone(), version.to_string()));
    }
    // By name: the JSON map's own order depends on serde_json features of the whole build.
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn py(text: &str) -> Packages {
        Packages {
            kind: EnvironmentKind::Python,
            manifest: text.into(),
            lock: None,
        }
    }

    fn node(text: &str) -> Packages {
        Packages {
            kind: EnvironmentKind::Node,
            manifest: text.into(),
            lock: None,
        }
    }

    #[test]
    fn python_requirements_are_canonical() {
        let a = py(
            "# data\npandas>=2.2  # tables\nnumpy==2.1.3\n\nrequests[socks]; python_version >= \"3.10\"\n",
        );
        let b = py(
            "numpy==2.1.3\nrequests[socks]; python_version >= \"3.10\"\npandas>=2.2\npandas>=2.2\n",
        );
        assert_eq!(a.canonical().unwrap(), b.canonical().unwrap());
        assert_eq!(a.names(), ["pandas", "numpy", "requests"]);
        assert_eq!(a.summary(), "pandas, numpy, requests");
        assert_eq!(py("a\nb\nc\nd\ne").summary(), "a, b, c and 2 more");
    }

    #[test]
    fn hashes_and_continuations_are_kept() {
        let p = py(
            "tabulate==0.9.0 \\\n    --hash=sha256:0095b12bf5966de529c0feb1fa08671671b3368eec77d7ef7ab114be2c068b3c\n",
        );
        assert_eq!(
            p.canonical().unwrap(),
            "tabulate==0.9.0 --hash=sha256:0095b12bf5966de529c0feb1fa08671671b3368eec77d7ef7ab114be2c068b3c\n"
        );
    }

    #[test]
    fn only_registry_packages_are_accepted() {
        for bad in [
            "-r other.txt",
            "--index-url https://evil.example/simple",
            "-e .",
            "./local",
            "/abs/path",
            "pkg @ https://example.com/pkg.whl",
            "git+https://github.com/x/y",
            "pandas --pre",
            "pandas --hash=md5:abc",
            "",
            "# only a comment",
        ] {
            assert!(py(bad).validate().is_err(), "{bad:?} must be refused");
        }
        assert!(py("Django>=5,<6\n").validate().is_ok());
        assert!(
            Packages {
                lock: Some("{}".into()),
                ..py("x")
            }
            .validate()
            .is_err()
        );
    }

    #[test]
    fn node_dependencies_come_from_the_registry() {
        let ok = node(
            r#"{"name":"app","dependencies":{"ms":"2.1.3","@scope/pkg":"^1.2.0","lodash":"~4.17.0"},"scripts":{"x":"y"}}"#,
        );
        assert!(ok.validate().is_ok());
        assert_eq!(ok.names(), ["@scope/pkg", "lodash", "ms"]);
        for bad in [
            r#"{"dependencies":{"x":"git+https://github.com/a/b"}}"#,
            r#"{"dependencies":{"x":"file:../x"}}"#,
            r#"{"dependencies":{"x":"user/repo"}}"#,
            r#"{"dependencies":{"x":"workspace:*"}}"#,
            r#"{"dependencies":{"../x":"1"}}"#,
            r#"{"dependencies":{}}"#,
            r#"{"devDependencies":{"x":"1"}}"#,
            "not json",
        ] {
            assert!(node(bad).validate().is_err(), "{bad} must be refused");
        }
        let locked = Packages {
            lock: Some(r#"{"lockfileVersion":3}"#.into()),
            ..ok.clone()
        };
        assert!(locked.validate().is_ok());
        let bad_lock = Packages {
            lock: Some("{}".into()),
            ..ok
        };
        assert!(bad_lock.validate().is_err());
    }
}
