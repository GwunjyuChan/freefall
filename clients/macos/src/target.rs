//! `--private NAME` to one app instance (pid plus kernel start time).
//!
//! Candidates are the running applications ScreenCaptureKit lists. NAME
//! matches the app's name, its bundle identifier or its executable's file
//! name, case-insensitively; `pid:N` names one process. More than one
//! instance is refused: the user must pick one.

use freefall_client_core::privacy::TargetBinding;

#[derive(Debug, Clone, PartialEq)]
pub struct Candidate {
    pub binding: TargetBinding,
    pub names: Vec<String>,
}

pub fn resolve(query: &str, candidates: &[Candidate]) -> Result<TargetBinding, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("--private needs an app name".into());
    }
    let mut hits: Vec<TargetBinding> = if let Some(pid) = q.strip_prefix("pid:") {
        let pid: u32 = pid.parse().map_err(|_| "pid:N needs a number")?;
        candidates
            .iter()
            .filter(|c| c.binding.pid == pid)
            .map(|c| c.binding)
            .collect()
    } else {
        let q = q.to_lowercase();
        candidates
            .iter()
            .filter(|c| c.names.iter().any(|n| n.trim().to_lowercase() == q))
            .map(|c| c.binding)
            .collect()
    };
    hits.sort_by_key(|b| (b.pid, b.start_time));
    hits.dedup();
    match hits.as_slice() {
        [one] => Ok(*one),
        [] => Err(format!("--private {q}: no running app has that name")),
        many => Err(format!(
            "--private {q}: {} running instances; pick one with --private pid:N ({})",
            many.len(),
            many.iter().map(|b| b.pid.to_string()).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// The last path component of an executable path.
pub fn file_name(path: &str) -> Option<String> {
    path.rsplit('/').next().filter(|s| !s.is_empty()).map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(pid: u32, names: &[&str]) -> Candidate {
        Candidate {
            binding: TargetBinding {
                pid,
                start_time: pid as u64 * 10,
            },
            names: names.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn resolves_one_instance_and_refuses_ambiguity() {
        let list = [
            c(10, &["TextEdit", "com.apple.TextEdit", "TextEdit"]),
            c(20, &["Safari"]),
            c(30, &["Safari"]),
        ];
        assert_eq!(resolve("textedit", &list).unwrap().pid, 10);
        assert_eq!(resolve("com.apple.textedit", &list).unwrap().pid, 10);
        assert!(resolve("safari", &list).unwrap_err().contains("2 running instances"));
        assert_eq!(resolve("pid:30", &list).unwrap().pid, 30);
        assert!(resolve("pid:99", &list).is_err());
        assert!(resolve("pid:x", &list).is_err());
        assert!(resolve("Notes", &list).is_err());
        assert!(resolve(" ", &list).is_err());
        assert_eq!(
            file_name("/Applications/TextEdit.app/Contents/MacOS/TextEdit").as_deref(),
            Some("TextEdit")
        );
        assert_eq!(file_name("/x/"), None);
    }
}
