use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use agy_core::QuotaSnapshotRecord;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountMode {
    Host,
    IsolatedHome,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountProfile {
    pub label: String,
    pub mode: AccountMode,
    pub home_dir: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BestAccountRec {
    pub group_name: String,
    pub account_label: String,
    pub effective_pct: f64,
    pub weekly_pct: Option<f64>,
    pub shortest_reset_ms: Option<i64>,
}

/// Discovers the primary `host` profile plus any isolated `$HOME` profiles matching
/// `~/.gemini-pro*` or `~/.agy-profile*`, natural-sorted by trailing digits.
pub fn discover_accounts(home_dir: &Path) -> Vec<AccountProfile> {
    let mut profiles = vec![AccountProfile {
        label: "host".to_string(),
        mode: AccountMode::Host,
        home_dir: home_dir.to_path_buf(),
    }];

    let Ok(entries) = fs::read_dir(home_dir) else {
        return profiles;
    };

    let mut extras: Vec<(u64, String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let suffix = name
            .strip_prefix(".gemini-pro")
            .or_else(|| name.strip_prefix(".agy-profile"));
        if let Some(suf) = suffix {
            let label = if suf.is_empty() {
                name.trim_start_matches('.').to_string()
            } else {
                format!("agy{suf}")
            };
            let sort_num = suf.parse::<u64>().unwrap_or(u64::MAX);
            extras.push((sort_num, label, p));
        }
    }

    extras.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    for (_, label, path) in extras {
        profiles.push(AccountProfile {
            label,
            mode: AccountMode::IsolatedHome,
            home_dir: path,
        });
    }
    profiles
}

/// Generalized Best-Account ranking across EVERY dynamically discovered quota group
/// (zero hardcoded pool names!).
///
/// Ranking tuple per group (maximized):
/// `(eff_bucket (1%), wk_bucket (0.1%), sooner_score (-reset_ms if short window < 100%))`.
pub fn rank_best_accounts(
    latest_by_account: &HashMap<String, Vec<QuotaSnapshotRecord>>,
) -> Vec<BestAccountRec> {
    let mut groups: BTreeSet<String> = BTreeSet::new();
    for snaps in latest_by_account.values() {
        for s in snaps {
            groups.insert(s.group_name.clone());
        }
    }

    let mut recs = Vec::new();
    for group in groups {
        let mut best: Option<((i64, i64, i64), BestAccountRec)> = None;

        for (account, snaps) in latest_by_account {
            let matching: Vec<&QuotaSnapshotRecord> = snaps
                .iter()
                .filter(|s| s.group_name == group && !s.disabled)
                .collect();
            if matching.is_empty() {
                continue;
            }

            let wk = matching
                .iter()
                .find(|s| s.window_label.eq_ignore_ascii_case("weekly"))
                .and_then(|s| s.remaining_fraction);
            let shortest = matching
                .iter()
                .find(|s| !s.window_label.eq_ignore_ascii_case("weekly"));
            let short_rem = shortest.and_then(|s| s.remaining_fraction);
            let short_reset = shortest.and_then(|s| s.reset_time_ms);

            let eff = match (short_rem, wk) {
                (Some(a), Some(b)) => a.min(b),
                (Some(a), None) => a,
                (None, Some(b)) => b,
                (None, None) => continue,
            };
            let wk_val = wk.unwrap_or(1.0);
            let eff_bucket = (eff * 100.0).round() as i64;
            let wk_bucket = (wk_val * 1000.0).round() as i64;
            let sooner_score = match (short_rem, short_reset) {
                (Some(r), Some(rt)) if r < 0.995 => -rt,
                _ => i64::MIN,
            };
            let key = (eff_bucket, wk_bucket, sooner_score);

            let rec = BestAccountRec {
                group_name: group.clone(),
                account_label: account.clone(),
                effective_pct: eff * 100.0,
                weekly_pct: wk.map(|w| w * 100.0),
                shortest_reset_ms: short_reset,
            };

            if best
                .as_ref()
                .is_none_or(|(bk, brec)| key > *bk || (key == *bk && account < &brec.account_label))
            {
                best = Some((key, rec));
            }
        }

        if let Some((_, rec)) = best {
            recs.push(rec);
        }
    }
    recs
}

#[cfg(test)]
mod tests {
    use super::*;
    use agy_core::SourceKind;

    fn mk(
        acct: &str,
        group: &str,
        window: &str,
        rem: f64,
        reset: Option<i64>,
    ) -> QuotaSnapshotRecord {
        QuotaSnapshotRecord {
            account_label: acct.into(),
            timestamp_ms: 1000,
            group_name: group.into(),
            bucket_id: format!("{group}-{window}"),
            window_label: window.into(),
            remaining_fraction: Some(rem),
            reset_time_ms: reset,
            disabled: false,
            tier_name: None,
            tier_multiplier: None,
            source_kind: SourceKind::CliUsage,
        }
    }

    #[test]
    fn ranks_arbitrary_pools_and_prefers_sooner_reset_on_tie() {
        let mut map = HashMap::new();
        map.insert(
            "host".to_string(),
            vec![
                mk("host", "Gemini 9 Nebula", "5h", 0.80, Some(50_000)),
                mk("host", "Gemini 9 Nebula", "weekly", 0.90, Some(900_000)),
                mk("host", "Claude & GPT", "5h", 0.50, Some(20_000)),
            ],
        );
        map.insert(
            "agy2".to_string(),
            vec![
                mk("agy2", "Gemini 9 Nebula", "5h", 0.80, Some(10_000)), // ties -> resets sooner!
                mk("agy2", "Gemini 9 Nebula", "weekly", 0.90, Some(900_000)),
                mk("agy2", "Claude & GPT", "5h", 0.95, Some(20_000)),
            ],
        );
        let recs = rank_best_accounts(&map);
        assert_eq!(recs.len(), 2);
        let neb = recs
            .iter()
            .find(|r| r.group_name == "Gemini 9 Nebula")
            .unwrap();
        assert_eq!(neb.account_label, "agy2");
        let cl = recs
            .iter()
            .find(|r| r.group_name == "Claude & GPT")
            .unwrap();
        assert_eq!(cl.account_label, "agy2");
    }
}
