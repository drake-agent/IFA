//! The installed-app list as kept between calls: one rule for when a kept
//! list answers (no refresh asked and a list kept, an empty one included)
//! and one for keeping (only a fetched list, so a failed or abandoned
//! refresh leaves the old one in place).

use crate::model::link::AppEntry;

/// At most one kept app list.
#[derive(Debug, Default)]
pub(super) struct AppCache(Option<Vec<AppEntry>>);

impl AppCache {
    /// The kept list, unless a refresh is asked for or none is kept yet.
    pub(super) fn hit(&self, refresh: bool) -> Option<Vec<AppEntry>> {
        if refresh { None } else { self.0.clone() }
    }

    /// Keep a freshly fetched list in place of the old one; the list.
    pub(super) fn keep(&mut self, list: Vec<AppEntry>) -> Vec<AppEntry> {
        self.0 = Some(list.clone());
        list
    }
}
