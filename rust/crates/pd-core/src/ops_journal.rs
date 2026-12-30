//! Thread-safe ring-buffer operations journal matching `backend/ops_journal.py`.

use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

const GLOBAL_MAX: usize = 600;
const SESSION_MAX: usize = 400;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpLogEntry {
    pub id: u64,
    pub ts: String,
    pub session_id: String,
    pub level: String,
    pub source: String,
    pub stage: String,
    pub message: String,
    pub duration_s: Option<f64>,
    pub details: Value,
}

#[derive(Default)]
struct JournalState {
    seq: u64,
    global: VecDeque<OpLogEntry>,
    by_session: HashMap<String, VecDeque<OpLogEntry>>,
}

#[derive(Default)]
pub struct OpsJournal {
    inner: Mutex<JournalState>,
}

impl OpsJournal {
    pub fn new() -> Self {
        Self::default()
    }

    #[allow(clippy::too_many_arguments)]
    pub fn record_op(
        &self,
        session_id: Option<&str>,
        stage: &str,
        message: &str,
        level: &str,
        source: &str,
        duration_s: Option<f64>,
        details: Option<Value>,
    ) -> OpLogEntry {
        let lvl = match level.trim().to_ascii_lowercase().as_str() {
            "warn" => "warn",
            "error" => "error",
            _ => "info",
        };
        let dur = duration_s.map(|d| (d * 1000.0).round() / 1000.0);
        let msg: String = message.chars().take(1200).collect();
        let now = Local::now().format("%Y-%m-%d %H:%M:%S").to_string();

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.seq += 1;
        let entry = OpLogEntry {
            id: guard.seq,
            ts: now,
            session_id: session_id.unwrap_or("global").to_string(),
            level: lvl.to_string(),
            source: if source.trim().is_empty() {
                "backend".to_string()
            } else {
                source.to_string()
            },
            stage: if stage.trim().is_empty() {
                "system".to_string()
            } else {
                stage.to_string()
            },
            message: msg,
            duration_s: dur,
            details: details.unwrap_or_else(|| Value::Object(serde_json::Map::new())),
        };

        if guard.global.len() >= GLOBAL_MAX {
            guard.global.pop_front();
        }
        guard.global.push_back(entry.clone());

        if let Some(sid) = session_id {
            let buf = guard
                .by_session
                .entry(sid.to_string())
                .or_insert_with(|| VecDeque::with_capacity(SESSION_MAX));
            if buf.len() >= SESSION_MAX {
                buf.pop_front();
            }
            buf.push_back(entry.clone());
        }

        entry
    }

    pub fn get_ops(&self, session_id: Option<&str>, limit: usize, level: Option<&str>) -> Vec<OpLogEntry> {
        let lim = limit.clamp(1, 600);
        let lvl_filter = level
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| matches!(s.as_str(), "info" | "warn" | "error"));

        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<OpLogEntry> = match session_id {
            Some(sid) if guard.by_session.contains_key(sid) => {
                guard.by_session[sid].iter().cloned().collect()
            }
            Some(sid) => guard
                .global
                .iter()
                .filter(|e| e.session_id == sid || e.session_id == "global")
                .cloned()
                .collect(),
            None => guard.global.iter().cloned().collect(),
        };

        if let Some(ref f) = lvl_filter {
            items.retain(|e| e.level == *f);
        }

        if items.len() > lim {
            items.split_off(items.len() - lim)
        } else {
            items
        }
    }

    pub fn clear_ops(&self, session_id: Option<&str>) -> usize {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sid) = session_id {
            if let Some(buf) = guard.by_session.get_mut(sid) {
                let n = buf.len();
                buf.clear();
                return n;
            }
        }
        let n = guard.global.len();
        guard.global.clear();
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ops_journal_records_filters_and_clears() {
        let j = OpsJournal::new();
        j.record_op(Some("s1"), "ui", "loaded", "info", "client", None, None);
        j.record_op(Some("s1"), "gen", "oops", "error", "backend", Some(1.2345), None);
        j.record_op(Some("s2"), "ui", "other", "warn", "client", None, None);

        assert_eq!(j.get_ops(Some("s1"), 50, None).len(), 2);
        let errs = j.get_ops(Some("s1"), 50, Some("error"));
        assert_eq!(errs.len(), 1);
        assert_eq!(errs[0].duration_s, Some(1.235));
        assert_eq!(j.clear_ops(Some("s1")), 2);
        assert!(j.get_ops(Some("s1"), 50, None).is_empty());
        assert_eq!(j.get_ops(Some("s2"), 50, None).len(), 1);
    }
}
