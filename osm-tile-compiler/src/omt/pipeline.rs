//! Streaming parallel renderer. Long-lived workers pull queued work, evaluate
//! it, render the resulting features, and write their records into their own
//! sorters. Work is either features the caller already classified (supplements,
//! deferred features) or OSM assembly jobs that workers turn into sources and
//! classify themselves. Every record carries its source's ordinal, so the final
//! merge reproduces serial insertion order no matter which worker rendered what.
use super::{
    ingest::Job,
    profile::{Contribution as _, FeatureFilter, Profile},
    render,
    store::{AttrKey, MetadataSummary, Seq, SortBudget, Sorter, Store},
    types::{Feature, Source},
};
use crate::compile_area::Region;
use crate::tile_geometry::TileGeometry;
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use std::{
    fs,
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

// Starting in-memory sort budget per worker, counted in spilled frame bytes.
// It is not divided among workers, so the number of spilled runs follows the
// data size rather than the thread count. Compact frames hold about four times
// as many records per byte as the earlier format did at 32 MiB, so 8 MiB keeps
// the records per run, the run count and the peak memory where they were.
// Compiles that spill many runs grow it (`SortBudget`).
const WORKER_SORT_BYTES: usize = 8 * 1024 * 1024;
// Bytes the sort spills per byte of the input PBF, at zoom 14 with every layer:
// 2.5 to 2.9 for Berlin, Pomorskie and Malopolskie (2026-11-18 extracts), and
// 2.9 for the three merged into one. Erring high costs a little memory; erring
// low, a short merge of the smallest runs. A smaller area, zoom range or layer
// selection spills less than estimated; see `SortBudget` for how that is kept
// from growing the buffers.
const SPILL_PER_INPUT_BYTE: u64 = 3;

/// The tile sort's buffers for `threads` workers compiling an input PBF of
/// `input_bytes`. Together they may hold `requested_memory`, or else half of
/// what the machine has available when rendering starts; the other half is
/// left to what the compile already holds and still grows.
pub(super) fn sort_budget(
    threads: usize,
    requested_memory: Option<u64>,
    input_bytes: Option<u64>,
) -> SortBudget {
    let memory =
        requested_memory.or_else(|| crate::memory::available_bytes().map(|bytes| bytes / 2));
    SortBudget::new(WORKER_SORT_BYTES, memory, threads)
        .expecting(input_bytes.map(|bytes| bytes.saturating_mul(SPILL_PER_INPUT_BYTE)))
}
// Features travel in small batches: a wake-up per feature costs the producer
// more than rendering most features does.
const BATCH_FEATURES: usize = 16;
const QUEUE_BATCHES_PER_WORKER: usize = 2;

enum Work<P> {
    /// Features with their source ordinal and position in that source's output.
    Features(Vec<(u64, u32, Feature)>),
    Osm(Job<P>),
}

struct Output {
    runs: Vec<PathBuf>,
    metadata: MetadataSummary,
    sources: u64,
    features: u64,
    /// The features the worker spilled for a feature export.
    spilled: Option<crate::features::Spilled>,
}
/// A worker failure with the ordinal of the source that caused it.
type Failure = (u64, String);

/// Counts of what the workers evaluated from OSM jobs.
#[derive(Debug)]
pub(super) struct Totals {
    pub sources: u64,
    pub features: u64,
    /// Every worker's spilled features, for a feature export.
    pub spills: Vec<crate::features::Spilled>,
}

/// State shared by the producer and the workers.
struct Shared<P: Profile> {
    failed: AtomicBool,
    /// Raised when the compile is cancelled: workers drop what is queued.
    cancelled: Arc<AtomicBool>,
    /// Messages fully processed; `Pipeline::sync` waits for it to catch up.
    done: Mutex<u64>,
    progress: Condvar,
    contributions: Mutex<Vec<(u64, P::Contribution)>>,
}

impl<P: Profile> Shared<P> {
    fn new(cancelled: Arc<AtomicBool>) -> Self {
        Self {
            failed: AtomicBool::new(false),
            cancelled,
            done: Mutex::new(0),
            progress: Condvar::new(),
            contributions: Mutex::new(Vec::new()),
        }
    }
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(super) struct Pipeline<P: Profile> {
    sender: Option<Sender<Work<P>>>,
    workers: Vec<JoinHandle<Result<Output, Failure>>>,
    shared: Arc<Shared<P>>,
    batch: Vec<(u64, u32, Feature)>,
    sent: u64,
    blocked: crate::profiling::Accumulator,
    budget: Arc<SortBudget>,
    threads: usize,
}

impl<P: Profile> Pipeline<P> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        store: &Store,
        threads: usize,
        budget: SortBudget,
        region: Region,
        zooms: (u8, u8),
        selection: Arc<dyn FeatureFilter>,
        cancelled: Arc<AtomicBool>,
        export: Option<PathBuf>,
    ) -> Result<Self, String> {
        Self::with_budget(
            store,
            threads,
            Arc::new(budget),
            region,
            zooms,
            selection,
            cancelled,
            export,
        )
    }

    /// With `export`, every feature rendered is also spilled into that
    /// directory for a feature export (`crate::features`).
    #[allow(clippy::too_many_arguments)]
    fn with_budget(
        store: &Store,
        threads: usize,
        worker_budget: Arc<SortBudget>,
        region: impl Into<Region>,
        (min_zoom, max_zoom): (u8, u8),
        selection: Arc<dyn FeatureFilter>,
        cancelled: Arc<AtomicBool>,
        export: Option<PathBuf>,
    ) -> Result<Self, String> {
        let region = region.into();
        let (sender, receiver) = bounded(threads * QUEUE_BATCHES_PER_WORKER);
        let mut pipeline = Self {
            sender: Some(sender),
            workers: Vec::new(),
            shared: Arc::new(Shared::new(cancelled)),
            batch: Vec::with_capacity(BATCH_FEATURES),
            sent: 0,
            blocked: crate::profiling::Accumulator::new("omt_render_channel_blocked"),
            budget: worker_budget.clone(),
            threads,
        };
        // On a spawn error `pipeline` drops, which stops and joins any workers.
        for worker in 0..threads {
            let receiver = receiver.clone();
            let sorter = store.sorter(worker, &worker_budget);
            let shared = pipeline.shared.clone();
            let region = region.clone();
            let selection = selection.clone();
            let spill = export
                .clone()
                .map(|directory| crate::features::Spill::new(directory, worker));
            let handle = std::thread::Builder::new()
                .name(format!("omt-render-{worker}"))
                .spawn(move || {
                    let target = Target {
                        region: &region,
                        min_zoom,
                        max_zoom,
                        selection: &*selection,
                    };
                    work(&receiver, sorter, &shared, target, spill)
                })
                .map_err(|e| format!("Start render worker: {e}"))?;
            pipeline.workers.push(handle);
        }
        Ok(pipeline)
    }

    /// Queues a source's features, draining `features`; blocks while the queue
    /// is full. `source` orders the source among all others.
    pub fn push_source(&mut self, source: u64, features: &mut Vec<Feature>) -> Result<(), String> {
        if self.stopped() {
            return Err(self.abort());
        }
        for (index, feature) in features.drain(..).enumerate() {
            self.batch.push((source, index as u32, feature));
            if self.batch.len() >= BATCH_FEATURES {
                self.send_batch()?;
            }
        }
        Ok(())
    }

    /// Queues an OSM assembly job; blocks while the queue is full.
    pub fn submit(&mut self, job: Job<P>) -> Result<(), String> {
        if self.stopped() {
            return Err(self.abort());
        }
        self.send(Work::Osm(job))
    }

    fn send_batch(&mut self) -> Result<(), String> {
        if self.batch.is_empty() {
            return Ok(());
        }
        let batch = std::mem::replace(&mut self.batch, Vec::with_capacity(BATCH_FEATURES));
        self.send(Work::Features(batch))
    }

    fn send(&mut self, work: Work<P>) -> Result<(), String> {
        let sender = self
            .sender
            .as_ref()
            .ok_or("Render pipeline already finished")?;
        let sent = match sender.try_send(work) {
            Ok(()) => Ok(()),
            // Only time the main thread when it actually has to wait.
            Err(TrySendError::Full(work)) => {
                crate::stage_profile::time(crate::stage_profile::Counter::RenderQueueFull, || {
                    self.blocked.measure(|| sender.send(work))
                })
                .map_err(drop)
            }
            Err(TrySendError::Disconnected(_)) => Err(()),
        };
        match sent {
            Ok(()) => {
                self.sent += 1;
                Ok(())
            }
            Err(()) => Err(self.abort()),
        }
    }

    /// Sets the memory the workers' sort buffers may hold together from
    /// their next spill on.
    pub fn resize_sort_memory(&self, memory: u64) {
        self.budget.resize(memory, self.threads);
    }

    /// Whether a worker failed or the compile was cancelled.
    fn stopped(&self) -> bool {
        self.shared.failed.load(Ordering::Relaxed) || self.shared.cancelled.load(Ordering::Relaxed)
    }

    /// How many queued items the workers have finished.
    pub fn processed(&self) -> u64 {
        *lock(&self.shared.done)
    }

    /// Waits until the workers have processed everything queued so far.
    pub fn sync(&mut self) -> Result<(), String> {
        self.sync_with(|_, _| {})
    }

    /// [`Self::sync`], calling `progress` with the items processed and the
    /// items queued while it waits.
    pub fn sync_with(&mut self, mut progress: impl FnMut(u64, u64)) -> Result<(), String> {
        self.send_batch()?;
        let shared = self.shared.clone();
        let mut done = lock(&shared.done);
        while *done < self.sent {
            progress(*done, self.sent);
            // A worker that stopped while the queue is open failed or panicked.
            if self.stopped() || self.workers.iter().any(|w| w.is_finished()) {
                drop(done);
                return Err(self.abort());
            }
            done = shared
                .progress
                .wait_timeout(done, Duration::from_millis(20))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        Ok(())
    }

    /// What OSM sources added to the profile state, in source order. Call after
    /// `sync`.
    pub fn take_contributions(&mut self) -> Vec<(u64, P::Contribution)> {
        let mut all = std::mem::take(&mut *lock(&self.shared.contributions));
        all.sort_unstable_by_key(|(ordinal, _)| *ordinal);
        all
    }

    /// Waits for every queued item and hands all runs and metadata to `store`.
    pub fn finish(&mut self, store: &mut Store) -> Result<Totals, String> {
        self.send_batch()?;
        let drain = crate::profiling::Phase::start("omt_render_drain");
        let outputs = self.join()?;
        drop(drain);
        let mut metadata = MetadataSummary::default();
        let mut totals = Totals {
            sources: 0,
            features: 0,
            spills: Vec::new(),
        };
        for output in outputs {
            store.add_runs(output.runs);
            metadata.merge(output.metadata);
            totals.sources += output.sources;
            totals.features += output.features;
            totals.spills.extend(output.spilled);
        }
        metadata.apply(store);
        Ok(totals)
    }

    /// Stops the workers and returns the failure with the lowest ordinal.
    fn abort(&mut self) -> String {
        if self.shared.cancelled.load(Ordering::Relaxed) {
            // Workers drop what is queued and remove their runs.
            let _ = self.join().map(remove_runs);
            return crate::control::CANCELLED.into();
        }
        self.join()
            .err()
            .unwrap_or_else(|| "Render workers stopped unexpectedly".into())
    }

    /// Closes the queue and joins all workers. If any failed, every run file
    /// written so far is deleted and the earliest failure is returned.
    fn join(&mut self) -> Result<Vec<Output>, String> {
        self.sender = None;
        let mut outputs = Vec::new();
        let mut failure: Option<Failure> = None;
        for worker in self.workers.drain(..) {
            match worker.join() {
                Ok(Ok(output)) => outputs.push(output),
                Ok(Err(f)) => {
                    failure = Some(match failure.take() {
                        Some(old) => old.min(f),
                        None => f,
                    })
                }
                Err(payload) => {
                    failure.get_or_insert_with(|| {
                        let message = crate::panic_message(&*payload);
                        (u64::MAX, format!("Render worker panicked: {message}"))
                    });
                }
            }
        }
        match failure {
            None => Ok(outputs),
            Some((_, error)) => {
                remove_runs(outputs);
                Err(error)
            }
        }
    }
}

impl<P: Profile> Drop for Pipeline<P> {
    fn drop(&mut self) {
        if let Ok(outputs) = self.join() {
            remove_runs(outputs);
        }
    }
}

fn remove_runs(outputs: Vec<Output>) {
    for run in outputs.iter().flat_map(|o| &o.runs) {
        let _ = fs::remove_file(run);
    }
}

/// What a worker renders features into: the area, the zooms, and the layers
/// and names selected.
struct Target<'a> {
    region: &'a Region,
    min_zoom: u8,
    max_zoom: u8,
    selection: &'a dyn FeatureFilter,
}

struct Worker<'a, P: Profile> {
    sorter: Sorter,
    metadata: MetadataSummary,
    shared: &'a Shared<P>,
    target: Target<'a>,
    /// Output of the source being evaluated.
    features: Vec<Feature>,
    sources: u64,
    feature_count: u64,
    /// Set when work stopped because another worker failed.
    stopped: bool,
    /// The encoded attributes of the records being rendered.
    attrs_scratch: super::record_codec::AttrParts,
    /// Where features go for a feature export, if one was asked for.
    spill: Option<crate::features::Spill>,
}

impl<P: Profile> Worker<'_, P> {
    fn handle(&mut self, work: Work<P>) -> Result<(), Failure> {
        match work {
            Work::Features(batch) => {
                for (source, index, feature) in batch {
                    if self.shared.failed.load(Ordering::Relaxed)
                        || self.shared.cancelled.load(Ordering::Relaxed)
                    {
                        return Ok(());
                    }
                    self.render(
                        Seq {
                            source,
                            feature: index,
                            record: 0,
                        },
                        feature,
                    )
                    .map_err(|error| (source, error))?;
                }
                Ok(())
            }
            Work::Osm(job) => {
                let profile = job.profile.clone();
                let base = job.ordinal;
                let result = job.run(&mut |ordinal: u64, source: Source| {
                    if self.shared.failed.load(Ordering::Relaxed)
                        || self.shared.cancelled.load(Ordering::Relaxed)
                    {
                        self.stopped = true;
                        return Err(String::new());
                    }
                    self.sources += 1;
                    let mut contribution = P::Contribution::default();
                    profile.evaluate(&source, &mut self.features, &mut contribution);
                    drop(source);
                    self.feature_count += self
                        .features
                        .iter()
                        .map(|f| f.zoom_ranges().count() as u64)
                        .sum::<u64>();
                    let mut features = std::mem::take(&mut self.features);
                    for (index, feature) in features.drain(..).enumerate() {
                        let seq = Seq {
                            source: ordinal,
                            feature: index as u32,
                            record: 0,
                        };
                        self.render(seq, feature)?;
                    }
                    self.features = features;
                    if !contribution.is_empty() {
                        lock(&self.shared.contributions).push((ordinal, contribution));
                    }
                    Ok(())
                });
                match result {
                    Err(_) if self.stopped => Ok(()),
                    Err(error) => Err((base, error)),
                    Ok(()) => Ok(()),
                }
            }
        }
    }

    fn render(&mut self, seq: Seq, mut feature: Feature) -> Result<(), String> {
        // The profile has already evaluated the feature's source, so leaving
        // a feature out here changes no other layer; `seq` still counts it,
        // which keeps the order of the features kept.
        if !self.target.selection.keep(&mut feature) {
            return Ok(());
        }
        if let Some(spill) = &mut self.spill {
            export(spill, seq, &feature, &self.target)?;
        }
        #[cfg(feature = "benchmark-profiling")]
        super::render_dump::dump::record(
            &feature,
            self.target.region.bounds,
            self.target.min_zoom,
            self.target.max_zoom,
        );
        let mut index = 0u32;
        // The records of one zoom share everything but their tile and
        // geometry (`emit_records`), and those of one attribute version
        // share their attributes, so these are encoded once per version.
        // The layer summary only keeps the earliest sequence number of what
        // it sees, so it needs the attributes only of the first record of
        // each version: later ones carry the same fields with later
        // sequences. The zooms come in order.
        let mut attrs_version = None;
        let mut zooms: Option<(AttrKey, u8, u8)> = None;
        let mut observed_version = None;
        let attrs = &mut self.attrs_scratch;
        let metadata = &mut self.metadata;
        let sorter = &mut self.sorter;
        render::emit_records(
            feature,
            self.target.region,
            self.target.min_zoom,
            self.target.max_zoom,
            &mut |record, version| {
                let seq = Seq {
                    record: index,
                    ..seq
                };
                index = index
                    .checked_add(1)
                    .ok_or("Feature emitted too many records")?;
                if attrs_version != Some(version) {
                    attrs.clear();
                    super::record_codec::encode_split_attrs(&record.attrs, attrs);
                    attrs_version = Some(version);
                }
                // A line that collapsed on the tile grid only takes part in
                // merging; it is never written, so the layer summary skips it.
                if !matches!(&record.geometry, TileGeometry::Line { paths, .. } if paths.is_empty())
                {
                    if observed_version != Some(version) {
                        metadata.observe_encoded_fields(record, seq, &attrs.keys);
                        observed_version = Some(version);
                    }
                    match &mut zooms {
                        Some((_, _, last)) => *last = record.zoom,
                        None => zooms = Some((record.layer.clone(), record.zoom, record.zoom)),
                    }
                }
                sorter.add_record(record, seq, attrs)
            },
        )?;
        if let Some((layer, first, last)) = zooms {
            metadata.observe_zooms(&layer, first, last);
        }
        Ok(())
    }
}

/// Spills `feature` for a feature export, as the compile writes it: within
/// its zooms and bounds, with its attributes (the profile's internal ones,
/// named `__...`, left out).
fn export(
    spill: &mut crate::features::Spill,
    seq: Seq,
    feature: &Feature,
    target: &Target,
) -> Result<(), String> {
    use geo::BoundingRect;
    let mut ranges = feature
        .zoom_ranges()
        .filter(|&(min, max)| min <= target.max_zoom && max >= target.min_zoom)
        .peekable();
    if ranges.peek().is_none() {
        return Ok(());
    }
    let Some(rect) = feature.geometry.bounding_rect() else {
        return Ok(());
    };
    let (min, max) = (rect.min(), rect.max());
    if !target.region.bounds.meets(min.x, min.y, max.x, max.y) {
        return Ok(());
    }
    let properties = feature
        .attrs
        .iter()
        .filter(|(key, _)| !key.starts_with("__"))
        .filter_map(|(key, value)| Some((&**key, crate::features::property(value)?)))
        .collect::<Vec<_>>();
    for (min_zoom, max_zoom) in ranges {
        spill.add(
            (seq.source, seq.feature),
            crate::features::ExportFeature {
                layer: &feature.layer,
                id: Some(feature.id).filter(|&id| id != 0),
                min_zoom: min_zoom.max(target.min_zoom),
                max_zoom: max_zoom.min(target.max_zoom),
                geometry: &feature.geometry,
                properties: properties.clone(),
            },
        )?;
    }
    Ok(())
}

fn work<P: Profile>(
    receiver: &Receiver<Work<P>>,
    sorter: Sorter,
    shared: &Shared<P>,
    target: Target,
    spill: Option<crate::features::Spill>,
) -> Result<Output, Failure> {
    let mut worker = Worker {
        sorter,
        metadata: MetadataSummary::default(),
        shared,
        target,
        features: Vec::with_capacity(8),
        sources: 0,
        feature_count: 0,
        stopped: false,
        attrs_scratch: Default::default(),
        spill,
    };
    let mut busy = crate::profiling::Accumulator::new("omt_render_worker_busy");
    while let Ok(work) = receiver.recv() {
        if shared.failed.load(Ordering::Relaxed) {
            break;
        }
        if shared.cancelled.load(Ordering::Relaxed) {
            // Dropping the sorter removes the runs it wrote; nothing more is
            // spilled.
            return Err((u64::MAX, crate::control::CANCELLED.into()));
        }
        let handled = crate::stage_profile::time(crate::stage_profile::Counter::RenderBusy, || {
            busy.measure(|| worker.handle(work))
        });
        if let Err(failure) = handled {
            shared.failed.store(true, Ordering::Relaxed);
            shared.progress.notify_all();
            return Err(failure);
        }
        *lock(&shared.done) += 1;
        shared.progress.notify_all();
    }
    if shared.cancelled.load(Ordering::Relaxed) {
        return Err((u64::MAX, crate::control::CANCELLED.into()));
    }
    let Worker {
        sorter,
        metadata,
        sources,
        feature_count,
        spill,
        ..
    } = worker;
    let spilled = spill
        .map(|spill| spill.finish())
        .transpose()
        .map_err(|error| {
            shared.failed.store(true, Ordering::Relaxed);
            (u64::MAX, error)
        })?;
    sorter
        .finish()
        .map(|runs| Output {
            runs,
            metadata,
            sources,
            features: feature_count,
            spilled,
        })
        .map_err(|error| {
            shared.failed.store(true, Ordering::Relaxed);
            (u64::MAX, error)
        })
}

#[cfg(test)]
mod tests {
    use super::super::selection::Selection;
    use super::super::store::{ArchiveHeader, MERGE_FAN_IN};
    use super::super::types::{Source, SourceKind};
    use super::*;
    type Pipeline = super::Pipeline<super::super::OmtProfile>;
    use crate::CompileBounds;
    use geo_types::{Geometry, LineString, Point, Polygon};

    fn feature(ordinal: usize, layer: &str, geometry: &Geometry<f64>) -> Feature {
        let source = Source {
            id: 12,
            osm_id: 1,
            kind: SourceKind::Way,
            source_layer: "osm".into(),
            tags: Default::default(),
            geometry: geometry.clone(),
            relations: vec![],
        };
        let mut feature = Feature::new(&source, layer.to_string(), geometry.clone(), 2, 4);
        feature
            .attrs
            .insert("ordinal".into(), serde_json::json!(ordinal));
        feature
            .attrs
            .insert("class".into(), serde_json::json!("cemetery"));
        feature.min_size = 0.;
        feature.min_size_at_max_zoom = 0.;
        feature
    }
    fn shapes() -> [(&'static str, Geometry<f64>); 3] {
        [
            ("poi", Geometry::Point(Point::new(1., 1.))),
            (
                "transportation",
                Geometry::LineString(LineString::from(vec![(-10., -8.), (0., 7.), (10., 8.)])),
            ),
            (
                "landuse",
                Geometry::Polygon(Polygon::new(
                    LineString::from(vec![(-8., -8.), (8., -8.), (8., 8.), (-8., 8.), (-8., -8.)]),
                    vec![],
                )),
            ),
        ]
    }

    #[test]
    fn serial_and_parallel_pipeline_publish_identical_archives() {
        let temp = tempfile::tempdir().unwrap();
        let bounds = CompileBounds::new(20., -20., 20., -20.);
        let shapes = shapes();
        // Repeated IDs/sort keys deliberately tie across workers; distinct
        // ordinal attributes reveal changed order.
        let features = (0..180)
            .map(|ordinal| {
                let (layer, geometry) = &shapes[ordinal % shapes.len()];
                feature(ordinal, layer, geometry)
            })
            .collect::<Vec<_>>();
        let mut archives = Vec::new();
        // The tiny budget makes every worker spill many runs.
        for (threads, budget) in [(1, WORKER_SORT_BYTES), (3, 4096), (7, 1), (2, 0)] {
            let workspace = temp.path().join(format!("work-{threads}"));
            fs::create_dir(&workspace).unwrap();
            let mut store = Store::new(&workspace).unwrap();
            // Budget 0 starts at one byte and grows: past `GROW_AFTER_RUNS`
            // each run is as large as the worker's earlier ones together.
            let limits = match budget {
                0 => Arc::new(SortBudget::new(1, Some(1 << 30), threads)),
                budget => SortBudget::fixed(budget),
            };
            let mut pipeline = Pipeline::with_budget(
                &store,
                threads,
                limits,
                bounds,
                (2, 4),
                Arc::new(Selection::default()),
                Default::default(),
                None,
            )
            .unwrap();
            for (ordinal, feature) in features.iter().cloned().enumerate() {
                pipeline
                    .push_source(ordinal as u64, &mut vec![feature])
                    .unwrap();
            }
            pipeline.finish(&mut store).unwrap();
            drop(pipeline);
            let runs = fs::read_dir(workspace.join("omt-tile-sort"))
                .unwrap()
                .count();
            // One-byte budgets force more runs than the merge fan-in, so
            // `finish` merges them in parallel groups before the final merge.
            assert!(budget != 1 || runs > MERGE_FAN_IN, "{runs} runs");
            let output = temp.path().join(format!("out-{threads}.pmtiles"));
            let archive = fs::File::create(&output).unwrap();
            assert!(
                store
                    .finish(
                        &archive,
                        &ArchiveHeader::for_test(bounds, 2, 4),
                        threads,
                        &crate::control::Control::detached()
                    )
                    .unwrap()
                    .tiles()
                    > 0
            );
            archives.push(fs::read(output).unwrap());
            assert!(!workspace.join("omt-tile-sort").exists());
        }
        assert_eq!(archives[0], archives[1]);
        assert_eq!(archives[0], archives[2]);
        assert_eq!(archives[0], archives[3]);
    }

    #[test]
    fn a_merge_pass_interrupted_at_any_group_resumes_to_the_same_archive() {
        let temp = tempfile::tempdir().unwrap();
        let bounds = CompileBounds::new(20., -20., 20., -20.);
        let shapes = shapes();
        let threads = 3;
        // Renders into a sort with more runs than one merge takes.
        let render = |workspace: &std::path::Path| {
            let mut store = Store::new(workspace).unwrap();
            let mut pipeline = Pipeline::with_budget(
                &store,
                threads,
                SortBudget::fixed(1),
                bounds,
                (2, 4),
                Arc::new(Selection::default()),
                Default::default(),
                None,
            )
            .unwrap();
            for ordinal in 0..180 {
                let (layer, geometry) = &shapes[ordinal % shapes.len()];
                let feature = feature(ordinal, layer, geometry);
                pipeline
                    .push_source(ordinal as u64, &mut vec![feature])
                    .unwrap();
            }
            pipeline.finish(&mut store).unwrap();
            store
        };
        let write = |store: Store, name: &str| {
            let output = temp.path().join(name);
            let archive = fs::File::create(&output).unwrap();
            store
                .finish(
                    &archive,
                    &ArchiveHeader::for_test(bounds, 2, 4),
                    threads,
                    &crate::control::Control::detached(),
                )
                .unwrap();
            fs::read(output).unwrap()
        };
        let reference = {
            let workspace = temp.path().join("reference");
            fs::create_dir(&workspace).unwrap();
            write(render(&workspace), "reference.pmtiles")
        };
        for groups_done in [0, 1] {
            let output = temp.path().join(format!("resumed-{groups_done}.pmtiles"));
            let (checkpoints, _) =
                crate::resume::Checkpoints::open(temp.path(), &output, "test".into()).unwrap();
            let workspace = checkpoints.directory().to_path_buf();
            let mut store = render(&workspace);
            let sort = store.checkpoint(checkpoints.clone()).unwrap();
            assert!(sort.runs.len() > MERGE_FAN_IN, "{} runs", sort.runs.len());
            checkpoints
                .commit_rendered(crate::resume::Rendered {
                    sort,
                    sources_processed: 0,
                    profile_features: 0,
                    supplement_seconds: 0.,
                    osm_seconds: 0.,
                    warnings: vec![],
                    osm_data: Default::default(),
                    data_layers: vec![],
                    features: None,
                })
                .unwrap();
            store.interrupt_merge_pass(groups_done);
            drop(store);
            let sort = checkpoints.rendered().unwrap().sort;
            assert!(!sort.pending.is_empty());
            let store = Store::resume(&workspace, &sort, checkpoints.clone()).unwrap();
            assert!(
                checkpoints.rendered().unwrap().sort.pending.is_empty(),
                "the recovered pass is recorded"
            );
            let resumed = write(store, &format!("resumed-{groups_done}.pmtiles"));
            assert!(resumed == reference, "{groups_done} groups done");
        }
    }

    #[test]
    fn worker_failure_surfaces_earliest_error_and_removes_runs() {
        let temp = tempfile::tempdir().unwrap();
        let bounds = CompileBounds::new(20., -20., 20., -20.);
        let shapes = shapes();
        let mut store = Store::new(temp.path()).unwrap();
        let mut pipeline = Pipeline::with_budget(
            &store,
            3,
            SortBudget::fixed(1),
            bounds,
            (2, 4),
            Arc::new(Selection::default()),
            Default::default(),
            None,
        )
        .unwrap();
        let mut error = None;
        // A layer name beyond the frame limit fails when encoded. Keep pushing
        // so a stopped pipeline must report the error rather than deadlock.
        for ordinal in 0..10_000 {
            let (layer, geometry) = &shapes[ordinal % shapes.len()];
            let layer = if ordinal == 40 {
                "x".repeat(70_000)
            } else {
                layer.to_string()
            };
            let feature = feature(ordinal, &layer, geometry);
            if let Err(e) = pipeline.push_source(ordinal as u64, &mut vec![feature]) {
                error = Some(e);
                break;
            }
        }
        let error = error.unwrap_or_else(|| pipeline.finish(&mut store).unwrap_err());
        assert!(error.contains("frame limit"), "{error}");
        drop(pipeline);
        assert_eq!(
            fs::read_dir(temp.path().join("omt-tile-sort"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn sync_waits_for_queued_work_and_reports_a_worker_failure() {
        let temp = tempfile::tempdir().unwrap();
        let bounds = CompileBounds::new(20., -20., 20., -20.);
        let (layer, geometry) = &shapes()[0];
        let store = Store::new(temp.path()).unwrap();
        let mut pipeline = Pipeline::with_budget(
            &store,
            3,
            SortBudget::fixed(1),
            bounds,
            (2, 4),
            Arc::new(Selection::default()),
            Default::default(),
            None,
        )
        .unwrap();
        for ordinal in 0..50 {
            let feature = feature(ordinal, layer, geometry);
            pipeline
                .push_source(ordinal as u64, &mut vec![feature])
                .unwrap();
        }
        pipeline.sync().unwrap();
        assert!(pipeline.take_contributions().is_empty());
        let bad = feature(50, &"x".repeat(70_000), geometry);
        pipeline.push_source(50, &mut vec![bad]).unwrap();
        let error = pipeline.sync().unwrap_err();
        assert!(error.contains("frame limit"), "{error}");
        drop(pipeline);
        assert_eq!(
            fs::read_dir(temp.path().join("omt-tile-sort"))
                .unwrap()
                .count(),
            0
        );
    }

    #[test]
    fn dropping_an_unfinished_pipeline_removes_runs() {
        let temp = tempfile::tempdir().unwrap();
        let bounds = CompileBounds::new(20., -20., 20., -20.);
        let store = Store::new(temp.path()).unwrap();
        let mut pipeline = Pipeline::with_budget(
            &store,
            2,
            SortBudget::fixed(1),
            bounds,
            (2, 4),
            Arc::new(Selection::default()),
            Default::default(),
            None,
        )
        .unwrap();
        let (layer, geometry) = &shapes()[0];
        for ordinal in 0..20 {
            let feature = feature(ordinal, layer, geometry);
            pipeline
                .push_source(ordinal as u64, &mut vec![feature])
                .unwrap();
        }
        drop(pipeline);
        assert_eq!(
            fs::read_dir(temp.path().join("omt-tile-sort"))
                .unwrap()
                .count(),
            0
        );
    }
}
