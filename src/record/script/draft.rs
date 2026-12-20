use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) const DRAFT: &str = "draft";
pub(super) const CLAIM: &str = "claim";
pub(super) const HIDDEN: &str = "hidden";

/// Draft names sort in start order: unix nanoseconds, kept increasing
/// within one process.
fn next_order() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::clock::unix_now().as_nanos() as u64;
    let mut last = LAST.load(Ordering::Relaxed);
    loop {
        let next = now.max(last + 1);
        match LAST.compare_exchange(last, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(seen) => last = seen,
        }
    }
}

/// A new empty private draft `<drafts>/<key>.<20-digit order>-<32 hex>.draft`,
/// never one that exists. Its order is above every pending file of that
/// phone (its daemon holds the phone's lock), so a clock set back between
/// daemon runs never sorts a later recording first.
pub(super) fn new_draft(drafts: &Path, key: &str) -> std::io::Result<PathBuf> {
    let floor = std::fs::read_dir(drafts)?
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().to_string_lossy().to_string();
            let (stem, _) = draft_file(&file, key)?;
            order_of(stem)?.checked_add(1)
        })
        .max()
        .unwrap_or(0);
    for _ in 0..100 {
        let order = next_order().max(floor);
        let path = drafts.join(format!("{key}.{order:020}-{}.{DRAFT}", crate::paths::hex32()));
        match crate::paths::create_private_new(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free draft name"))
}

/// The stem and extension of `file` when it is exactly one of phone `key`'s
/// draft files: `<key>.<20 digits>-<32 hex>.<draft|claim|hidden>`.
pub(super) fn draft_file<'a>(file: &'a str, key: &str) -> Option<(&'a str, &'a str)> {
    let (stem, ext) = file.rsplit_once('.')?;
    let (owner, rest) = stem.split_once('.')?;
    let (order, hex) = rest.split_once('-')?;
    let ok = [DRAFT, CLAIM, HIDDEN].contains(&ext)
        && owner == key
        && order.len() == 20
        && order.bytes().all(|b| b.is_ascii_digit())
        && hex.len() == 32
        && hex.bytes().all(|b| b.is_ascii_hexdigit());
    ok.then_some((stem, ext))
}

/// A draft stem's order (`<key>.<order>-<hex>`).
fn order_of(stem: &str) -> Option<u64> {
    stem.split_once('.')?.1.split_once('-')?.0.parse().ok()
}

/// The recording a draft file belongs to: the 32 hex of its name.
pub(super) fn id_of(draft: &Path) -> String {
    let stem = draft.file_stem().unwrap_or_default().to_string_lossy();
    let id = stem.rsplit_once('-').map_or("", |(_, hex)| hex).to_string();
    assert_eq!(id.len(), 32, "a draft name ends in 32 hex: {}", draft.display());
    id
}
