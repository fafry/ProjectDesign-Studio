//! Persistent saved seeds manager matching `session_store.py` (`saved_seeds.json`).

use serde::{Deserialize, Serialize};
use std::path::Path;
use uuid::Uuid;

pub const MAX_SAVED_SEEDS: usize = 30;
pub const MAX_SEED_VAL: u32 = 2_147_483_647;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SeedEntry {
    pub seed: u32,
    pub note: String,
}

/// Generates a random seed in `[100, 999_999]`, matching `random.randint(100, 999999)`.
pub fn random_seed() -> u32 {
    let bytes = Uuid::new_v4().into_bytes();
    let val = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    100 + (val % (999_999 - 100 + 1))
}

/// Loads saved seeds from disk; returns an empty list on missing/corrupt files.
pub fn load_saved_seeds(path: &Path) -> Vec<SeedEntry> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<SeedEntry>>(&raw).unwrap_or_default()
}

/// Inserts/moves `seed_val` to the top of the list (deduplicated, capped at 30) and persists it.
pub fn save_seed_entry(path: &Path, seed_val: u32, note: &str) -> std::io::Result<Vec<SeedEntry>> {
    let mut seeds: Vec<SeedEntry> = load_saved_seeds(path)
        .into_iter()
        .filter(|s| s.seed != seed_val)
        .collect();

    let clean_note = {
        let trimmed = note.trim();
        if trimmed.is_empty() {
            format!("Seed #{seed_val}")
        } else {
            trimmed.chars().take(120).collect()
        }
    };

    seeds.insert(
        0,
        SeedEntry {
            seed: seed_val,
            note: clean_note,
        },
    );
    seeds.truncate(MAX_SAVED_SEEDS);
    write_seeds(path, &seeds)?;
    Ok(seeds)
}

/// Removes `seed_val` from disk if present and returns the updated list.
pub fn delete_seed_entry(path: &Path, seed_val: u32) -> std::io::Result<Vec<SeedEntry>> {
    let seeds: Vec<SeedEntry> = load_saved_seeds(path)
        .into_iter()
        .filter(|s| s.seed != seed_val)
        .collect();
    write_seeds(path, &seeds)?;
    Ok(seeds)
}

fn write_seeds(path: &Path, seeds: &[SeedEntry]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    let json = serde_json::to_string_pretty(seeds).map_err(std::io::Error::other)?;
    std::fs::write(path, json)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_crud_dedup_and_cap() {
        let tmp = std::env::temp_dir().join(format!("pd_seeds_test_{}.json", Uuid::new_v4()));
        assert!(load_saved_seeds(&tmp).is_empty());

        let s1 = save_seed_entry(&tmp, 42, "  Scandi  ").unwrap();
        assert_eq!(s1.len(), 1);
        assert_eq!(s1[0].note, "Scandi");

        let s2 = save_seed_entry(&tmp, 100, "").unwrap();
        assert_eq!(s2[0].seed, 100);
        assert_eq!(s2[0].note, "Seed #100");

        // Re-saving 42 moves it to front without duplicating.
        let s3 = save_seed_entry(&tmp, 42, "Updated").unwrap();
        assert_eq!(s3.len(), 2);
        assert_eq!(s3[0], SeedEntry { seed: 42, note: "Updated".into() });

        let s4 = delete_seed_entry(&tmp, 42).unwrap();
        assert_eq!(s4.len(), 1);
        assert_eq!(s4[0].seed, 100);

        for i in 0..35u32 {
            save_seed_entry(&tmp, 1000 + i, "x").unwrap();
        }
        assert_eq!(load_saved_seeds(&tmp).len(), MAX_SAVED_SEEDS);

        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn random_seed_in_expected_range() {
        for _ in 0..50 {
            let s = random_seed();
            assert!((100..=999_999).contains(&s));
        }
    }
}
