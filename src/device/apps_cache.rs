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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::config::Config;
    use crate::device::fake::Fake;
    use crate::device::session::Session;
    use crate::model::link::AppEntry;

    fn notes() -> AppEntry {
        AppEntry { bundle_identifier: "com.example.notes".into(), name: "Notes".into(), ..Default::default() }
    }

    #[test]
    fn a_link_keeps_no_list_of_its_own_by_default() {
        assert!(!Fake::new().link().caches_apps());
    }

    #[tokio::test]
    async fn a_session_keeps_an_uncached_links_list_until_a_refresh() {
        let fake = Fake::new();
        fake.with(|s| s.apps = vec![notes()]);
        let mut session = Session::new(fake.link(), Arc::new(Config::default()));
        assert!(!session.kept_apps());

        // First miss fetches; the next call is a hit even though the phone changed.
        assert_eq!(session.list_apps(false).await.unwrap(), vec![notes()]);
        assert!(session.kept_apps());
        fake.with(|s| s.apps = Vec::new());
        assert_eq!(session.list_apps(false).await.unwrap(), vec![notes()]);
        assert_eq!(fake.with(|s| s.app_lists), 1);

        // A refresh fetches again and replaces the kept list.
        assert_eq!(session.list_apps(true).await.unwrap(), Vec::<AppEntry>::new());
        assert_eq!(fake.with(|s| s.app_lists), 2);

        // An empty list is kept like any other.
        fake.with(|s| s.apps = vec![notes()]);
        assert_eq!(session.list_apps(false).await.unwrap(), Vec::<AppEntry>::new());
        assert_eq!(fake.with(|s| s.app_lists), 2);
    }

    // Real case: an agent asks for a refresh right after installing an app, but the
    // phone drops the request; the list it already had must still answer later calls.
    #[tokio::test]
    async fn a_failed_refresh_leaves_the_kept_list_usable() {
        let fake = Fake::new();
        fake.with(|s| s.apps = vec![notes()]);
        let mut session = Session::new(fake.link(), Arc::new(Config::default()));
        assert_eq!(session.list_apps(false).await.unwrap(), vec![notes()]);

        fake.with(|s| s.fail_app_list = Some(crate::reply::Fail::invalid("phone unreachable".to_string())));
        assert!(session.list_apps(true).await.is_err());
        assert_eq!(fake.with(|s| s.app_lists), 2);

        assert_eq!(session.list_apps(false).await.unwrap(), vec![notes()]);
        assert_eq!(fake.with(|s| s.app_lists), 2);
    }
}
