//! Reuse of text recognition on identical images.
//!
//! An agent often reads the same window several times in a row (one query per label it looks
//! for). When the window has not changed, the new capture has the same bytes as the last one,
//! and recognizing it again only costs time. The cache is keyed by the caller with everything
//! that decides the result: the session, the window, the image digest and the recognizer
//! languages. It holds recognizer output only, never image bytes.
use crate::Recognition;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

/// How many recognitions are kept, and for how long.
pub const CACHE_ENTRIES: usize = 16;
pub const CACHE_TTL: Duration = Duration::from_secs(120);

/// Everything that decides a recognition result. Two keys are equal only when the session,
/// the window, the exact image and the requested languages all match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheKey {
    pub session: String,
    pub window: String,
    pub image_sha256: String,
    pub languages: Vec<String>,
}

#[derive(Default)]
pub struct RecognitionCache(Mutex<VecDeque<(CacheKey, Instant, Recognition)>>);

impl RecognitionCache {
    /// A recognition of this exact image made recently in the same session, if any.
    pub fn get(&self, key: &CacheKey, now: Instant) -> Option<Recognition> {
        let mut entries = self.0.lock().ok()?;
        entries.retain(|(_, at, _)| now.saturating_duration_since(*at) < CACHE_TTL);
        entries
            .iter()
            .find(|(cached, _, _)| cached == key)
            .map(|(_, _, recognition)| recognition.clone())
    }

    /// Remember a recognition, dropping the oldest when full.
    pub fn put(&self, key: CacheKey, recognition: Recognition, now: Instant) {
        let Ok(mut entries) = self.0.lock() else {
            return;
        };
        entries.retain(|(cached, at, _)| {
            cached != &key && now.saturating_duration_since(*at) < CACHE_TTL
        });
        while entries.len() >= CACHE_ENTRIES {
            entries.pop_front();
        }
        entries.push_back((key, now, recognition));
    }

    /// Forget everything recognized for one session.
    pub fn forget_session(&self, session: &str) {
        if let Ok(mut entries) = self.0.lock() {
            entries.retain(|(key, _, _)| key.session != session);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Engine;

    fn key(session: &str, window: &str, digest: &str) -> CacheKey {
        CacheKey {
            session: session.into(),
            window: window.into(),
            image_sha256: digest.into(),
            languages: vec!["en-US".into()],
        }
    }

    fn recognition(width: u32) -> Recognition {
        Recognition {
            engine: Engine::WindowsMediaOcr,
            width,
            height: 10,
            lines: Vec::new(),
        }
    }

    #[test]
    fn reuses_only_an_identical_image_in_the_same_session_and_window() {
        let cache = RecognitionCache::default();
        let now = Instant::now();
        cache.put(key("a", "win:1", "d1"), recognition(1), now);
        assert_eq!(
            cache.get(&key("a", "win:1", "d1"), now),
            Some(recognition(1))
        );
        assert_eq!(cache.get(&key("a", "win:1", "d2"), now), None);
        assert_eq!(cache.get(&key("a", "win:2", "d1"), now), None);
        assert_eq!(cache.get(&key("b", "win:1", "d1"), now), None);
        let mut other_language = key("a", "win:1", "d1");
        other_language.languages = vec!["es-MX".into()];
        assert_eq!(cache.get(&other_language, now), None);
    }

    #[test]
    fn entries_expire_and_the_oldest_is_dropped_when_full() {
        let cache = RecognitionCache::default();
        let now = Instant::now();
        cache.put(key("a", "win:1", "old"), recognition(1), now);
        assert_eq!(cache.get(&key("a", "win:1", "old"), now + CACHE_TTL), None);
        for index in 0..=CACHE_ENTRIES {
            cache.put(key("a", "win:1", &index.to_string()), recognition(1), now);
        }
        assert_eq!(cache.get(&key("a", "win:1", "0"), now), None);
        assert!(
            cache
                .get(&key("a", "win:1", &CACHE_ENTRIES.to_string()), now)
                .is_some()
        );
        cache.forget_session("a");
        assert!(
            cache
                .get(&key("a", "win:1", &CACHE_ENTRIES.to_string()), now)
                .is_none()
        );
    }
}
