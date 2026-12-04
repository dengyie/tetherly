// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::error::CoreError;
use serde::{Deserialize, Serialize};
use std::path::{Component, Path};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OpenRule {
    pub app_id: String,
    pub url: String,
}

#[derive(Debug, Clone, Default)]
pub struct OpenAllowlist {
    rules: Vec<OpenRule>,
}

impl OpenAllowlist {
    pub fn from_rules(rules: Vec<OpenRule>) -> Result<Self, CoreError> {
        for r in &rules {
            if r.url.contains("://") && !is_local_scheme(&r.url) {
                return Err(CoreError::Json("remote url in allowlist".into()));
            }
            if r.url.contains("..") {
                return Err(CoreError::UnsafeFileName);
            }
        }
        Ok(Self { rules })
    }

    pub fn url_for(&self, app_id: &str) -> Option<&str> {
        self.rules
            .iter()
            .find(|r| glob_match(&r.app_id, app_id))
            .map(|r| r.url.as_str())
    }

    pub fn rules(&self) -> &[OpenRule] {
        &self.rules
    }

    /// Append one rule after validating it the same way `from_rules` does, so a
    /// rule added from the UI cannot be weaker than one loaded from config.
    pub fn push(&mut self, rule: OpenRule) -> Result<(), CoreError> {
        let mut next = self.rules.clone();
        next.push(rule);
        *self = Self::from_rules(next)?;
        Ok(())
    }

    /// Remove the first rule matching `app_id` (either exact match or rule pattern).
    /// Returns the removed rule if found.
    pub fn remove(&mut self, app_id: &str) -> Option<OpenRule> {
        if let Some(pos) = self.rules.iter().position(|r| r.app_id == app_id) {
            Some(self.rules.remove(pos))
        } else {
            None
        }
    }

    /// Remove all allowlist rules, returning the number of rules removed.
    pub fn clear(&mut self) -> usize {
        let count = self.rules.len();
        self.rules.clear();
        count
    }
}

fn is_local_scheme(url: &str) -> bool {
    let scheme = url.split(':').next().unwrap_or("");
    matches!(
        scheme,
        "weixin" | "wechat" | "alipay" | "taobao" | "tetherly"
    ) && !url.starts_with("http://")
        && !url.starts_with("https://")
}

fn glob_match(pattern: &str, value: &str) -> bool {
    if let Some(prefix) = pattern.strip_suffix('*') {
        value.starts_with(prefix)
    } else {
        pattern == value
    }
}

pub fn sanitize_file_name(name: &str) -> Result<String, CoreError> {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(CoreError::UnsafeFileName)?;
    if base.is_empty()
        || base == "."
        || base == ".."
        || base.contains('\0')
        || base.chars().any(|c| c.is_control())
    {
        return Err(CoreError::UnsafeFileName);
    }
    for c in Path::new(base).components() {
        if !matches!(c, Component::Normal(_)) {
            return Err(CoreError::UnsafeFileName);
        }
    }
    Ok(base.to_string())
}

/// Normalize a sanitized basename so it is legal on Windows NTFS/Win32 APIs:
/// replaces `:<>|?*"` and control characters (`0x00..=0x1F`) with `_`, strips
/// trailing ASCII spaces and dots (Win32 silently trims them, breaking path
/// identity), and prefixes reserved DOS device stems (`CON`, `PRN`, `AUX`,
/// `NUL`, `COM1..9`, `LPT1..9`, including superscript digits `¹²³` and stems
/// before the first `.` like `NUL.txt`) with `_`.
pub fn normalize_windows_file_name(name: &str) -> String {
    let replaced: String = name
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
                || (c as u32) <= 0x1F
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = replaced.trim_end_matches([' ', '.']);
    let base = if trimmed.is_empty() { "_" } else { trimmed };
    let stem = base.split('.').next().unwrap_or(base).trim_end_matches(' ');
    let upper = stem.to_ascii_uppercase();
    let is_reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || matches!(
            upper.as_str(),
            "COM1"
                | "COM2"
                | "COM3"
                | "COM4"
                | "COM5"
                | "COM6"
                | "COM7"
                | "COM8"
                | "COM9"
                | "COM\u{00B9}"
                | "COM\u{00B2}"
                | "COM\u{00B3}"
                | "LPT1"
                | "LPT2"
                | "LPT3"
                | "LPT4"
                | "LPT5"
                | "LPT6"
                | "LPT7"
                | "LPT8"
                | "LPT9"
                | "LPT\u{00B9}"
                | "LPT\u{00B2}"
                | "LPT\u{00B3}"
        );
    if is_reserved {
        format!("_{base}")
    } else {
        base.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_url_ok_remote_rejected_at_lookup_time() {
        let list = OpenAllowlist::from_rules(vec![OpenRule {
            app_id: "com.tencent.xin".into(),
            url: "weixin://".into(),
        }])
        .unwrap();
        assert_eq!(list.url_for("com.tencent.xin"), Some("weixin://"));
        assert_eq!(list.url_for("other"), None);
        assert!(OpenAllowlist::from_rules(vec![OpenRule {
            app_id: "x".into(),
            url: "https://evil.example".into(),
        }])
        .is_err());
    }

    #[test]
    fn basename_only() {
        assert_eq!(sanitize_file_name("a.txt").unwrap(), "a.txt");
        assert_eq!(sanitize_file_name("/tmp/../etc/passwd").unwrap(), "passwd");
        assert!(sanitize_file_name("..").is_err());
        assert!(sanitize_file_name("").is_err());
    }

    #[test]
    fn windows_filename_normalizer_handles_reserved_and_illegal_chars() {
        assert_eq!(
            normalize_windows_file_name("Screenshot 2026:12:01?.png"),
            "Screenshot 2026_12_01_.png"
        );
        assert_eq!(normalize_windows_file_name("CON"), "_CON");
        assert_eq!(normalize_windows_file_name("nul.txt"), "_nul.txt");
        assert_eq!(normalize_windows_file_name("com9.tar.gz"), "_com9.tar.gz");
        assert_eq!(normalize_windows_file_name("readme. . "), "readme");
        assert_eq!(normalize_windows_file_name("..."), "_");
        assert_eq!(
            normalize_windows_file_name("normal-中文.pdf"),
            "normal-中文.pdf"
        );
    }

    #[test]
    fn rule_removal_and_clearing() {
        let mut list = OpenAllowlist::default();
        list.push(OpenRule {
            app_id: "com.tencent.xin".into(),
            url: "weixin://".into(),
        })
        .unwrap();
        list.push(OpenRule {
            app_id: "com.eg.android.AlipayGphone".into(),
            url: "alipay://".into(),
        })
        .unwrap();
        assert_eq!(list.rules().len(), 2);

        let removed = list.remove("com.tencent.xin");
        assert_eq!(
            removed,
            Some(OpenRule {
                app_id: "com.tencent.xin".into(),
                url: "weixin://".into()
            })
        );
        assert_eq!(list.rules().len(), 1);
        assert_eq!(list.url_for("com.tencent.xin"), None);
        assert_eq!(
            list.url_for("com.eg.android.AlipayGphone"),
            Some("alipay://")
        );

        assert_eq!(list.remove("nonexistent"), None);

        let cleared_count = list.clear();
        assert_eq!(cleared_count, 1);
        assert_eq!(list.rules().len(), 0);
        assert_eq!(list.url_for("com.eg.android.AlipayGphone"), None);
    }
}
