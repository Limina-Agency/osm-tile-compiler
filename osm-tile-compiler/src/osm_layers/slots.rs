//! osm-pbf-ingest's pass 1 filters (`PrepareOptions::keep_nodes` and
//! `keep_relations`) are plain `fn` pointers, which cannot carry a filter
//! parsed at run time. A [`FilterSlot`] lends one: it parks the test in one of
//! a few global slots and hands out the `fn` that reads that slot, until it
//! is dropped. Runs at once each take their own slots; with every slot in
//! use, the next waits for one.
use osm_pbf_ingest::TagsRef;
use std::sync::{Arc, Condvar, Mutex, PoisonError, RwLock};

pub(crate) type TagTest = dyn Fn(&TagsRef<'_>) -> bool + Send + Sync;

const SLOTS: usize = 16;

static TESTS: [RwLock<Option<Arc<TagTest>>>; SLOTS] = [const { RwLock::new(None) }; SLOTS];
static IN_USE: Mutex<[bool; SLOTS]> = Mutex::new([false; SLOTS]);
static FREED: Condvar = Condvar::new();

fn test_in<const I: usize>(tags: &TagsRef<'_>) -> bool {
    TESTS[I]
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_some_and(|test| test(tags))
}

const FNS: [fn(&TagsRef<'_>) -> bool; SLOTS] = [
    test_in::<0>,
    test_in::<1>,
    test_in::<2>,
    test_in::<3>,
    test_in::<4>,
    test_in::<5>,
    test_in::<6>,
    test_in::<7>,
    test_in::<8>,
    test_in::<9>,
    test_in::<10>,
    test_in::<11>,
    test_in::<12>,
    test_in::<13>,
    test_in::<14>,
    test_in::<15>,
];

/// A test parked in a slot while this lives.
pub(crate) struct FilterSlot(usize);

impl FilterSlot {
    pub(crate) fn new(test: Arc<TagTest>) -> Self {
        let mut in_use = IN_USE.lock().unwrap_or_else(PoisonError::into_inner);
        let slot = loop {
            if let Some(slot) = in_use.iter().position(|used| !used) {
                break slot;
            }
            in_use = FREED.wait(in_use).unwrap_or_else(PoisonError::into_inner);
        };
        in_use[slot] = true;
        *TESTS[slot].write().unwrap_or_else(PoisonError::into_inner) = Some(test);
        Self(slot)
    }

    /// The `fn` that runs the test.
    pub(crate) fn test(&self) -> fn(&TagsRef<'_>) -> bool {
        FNS[self.0]
    }
}

impl Drop for FilterSlot {
    fn drop(&mut self) {
        *TESTS[self.0]
            .write()
            .unwrap_or_else(PoisonError::into_inner) = None;
        IN_USE.lock().unwrap_or_else(PoisonError::into_inner)[self.0] = false;
        FREED.notify_one();
    }
}
