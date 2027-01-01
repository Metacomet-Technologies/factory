//! Extended GPU telemetry persistence (v3): raw `gpu_details` and
//! `gpu_detail_processes` rows written with each sampling cycle, their hourly
//! rollups (`gpu_detail_hourly`, `gpu_process_hourly`), seven-day raw pruning
//! gated on the verified rollups, and the details history reads.
//!
//! Each rollup job follows the GPU job in `rollup.rs`: at most 5,000 ascending
//! IDs above its checkpoint per transaction, aggregates and checkpoint committed
//! together, and one full comparison against raw before publication.
use anyhow::{Context, Result, ensure};
use factory_db::rollup::{BATCH, HOUR_MS, ceil, floor};
use rusqlite::{
    Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter,
    types::{FromSql, Value},
};
use shared::{GpuDetail, GpuProcess, HW_SLOWDOWN_MASK};
use std::{collections::BTreeMap, fmt::Debug};

/// Raw extended readings and process rows are kept seven days, like `gpu_samples`.
pub const RETENTION_MS: i64 = 7 * 86_400_000;

/// Measurements summarized with count/sum/min/max/last, in column order.
const REALS: [&str; 13] = [
    "utilization_percent",
    "temperature_c",
    "power_w",
    "power_limit_w",
    "fan_percent",
    "clock_graphics_mhz",
    "clock_graphics_max_mhz",
    "clock_sm_mhz",
    "clock_sm_max_mhz",
    "clock_memory_mhz",
    "clock_memory_max_mhz",
    "encoder_percent",
    "decoder_percent",
];
/// States summarized with count/min/max/last.
const STATES: [&str; 5] = [
    "pstate",
    "pcie_gen",
    "pcie_gen_max",
    "pcie_width",
    "pcie_width_max",
];
const PROCESS_COLUMNS: &str = "id,ts_ms,pid,process_name,used_memory_mib";

fn reals(d: &GpuDetail) -> [Option<f64>; 13] {
    [
        Some(d.utilization_percent),
        Some(d.temperature_c),
        Some(d.power_w),
        d.power_limit_w,
        d.fan_percent,
        d.clock_graphics_mhz,
        d.clock_graphics_max_mhz,
        d.clock_sm_mhz,
        d.clock_sm_max_mhz,
        d.clock_memory_mhz,
        d.clock_memory_max_mhz,
        d.encoder_percent,
        d.decoder_percent,
    ]
}

fn states(d: &GpuDetail) -> [Option<i64>; 5] {
    [
        d.pstate,
        d.pcie_gen,
        d.pcie_gen_max,
        d.pcie_width,
        d.pcie_width_max,
    ]
    .map(|v| v.map(i64::from))
}

fn detail_columns() -> String {
    ["id", "ts_ms", "gpu_index"]
        .into_iter()
        .chain(REALS)
        .chain(STATES)
        .chain(["clock_event_reasons"])
        .collect::<Vec<_>>()
        .join(",")
}

/// The u64 bitmask keeps its 64 bits in a signed INTEGER.
fn mask_to_sql(mask: u64) -> i64 {
    mask as i64
}

fn mask_from_sql(value: i64) -> u64 {
    value as u64
}

pub fn insert_detail(db: &Connection, d: &GpuDetail) -> Result<()> {
    ensure!(
        reals(d).iter().flatten().all(|v| v.is_finite()),
        "nonfinite GPU detail value"
    );
    let mut values: Vec<Value> = vec![Value::Null, d.ts.into(), i64::from(d.index).into()];
    values.extend(reals(d).map(Value::from));
    values.extend(states(d).map(Value::from));
    values.push(d.clock_event_reasons.map(mask_to_sql).into());
    let placeholders = vec!["?"; values.len()].join(",");
    db.prepare_cached(&format!(
        "INSERT INTO gpu_details({}) VALUES ({placeholders})",
        detail_columns()
    ))?
    .execute(params_from_iter(values))?;
    Ok(())
}

pub fn insert_process(db: &Connection, ts: i64, p: &GpuProcess) -> Result<()> {
    ensure!(
        p.used_memory_mib.is_none_or(f64::is_finite),
        "nonfinite GPU process memory"
    );
    db.prepare_cached(&format!(
        "INSERT INTO gpu_detail_processes({PROCESS_COLUMNS}) VALUES (NULL,?1,?2,?3,?4)"
    ))?
    .execute(params![ts, p.pid, p.process_name, p.used_memory_mib])?;
    Ok(())
}

/// `detail_columns()` row: ID and reading.
fn detail(row: &Row<'_>) -> rusqlite::Result<(i64, GpuDetail)> {
    let real = |i: usize| row.get::<_, Option<f64>>(3 + i);
    let state = |i: usize| -> rusqlite::Result<Option<u8>> {
        row.get::<_, Option<i64>>(16 + i)?
            .map(|v| {
                u8::try_from(v).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(16 + i, v))
            })
            .transpose()
    };
    Ok((
        row.get(0)?,
        GpuDetail {
            ts: row.get(1)?,
            index: row.get(2)?,
            utilization_percent: row.get(3)?,
            temperature_c: row.get(4)?,
            power_w: row.get(5)?,
            power_limit_w: real(3)?,
            fan_percent: real(4)?,
            clock_graphics_mhz: real(5)?,
            clock_graphics_max_mhz: real(6)?,
            clock_sm_mhz: real(7)?,
            clock_sm_max_mhz: real(8)?,
            clock_memory_mhz: real(9)?,
            clock_memory_max_mhz: real(10)?,
            encoder_percent: real(11)?,
            decoder_percent: real(12)?,
            pstate: state(0)?,
            pcie_gen: state(1)?,
            pcie_gen_max: state(2)?,
            pcie_width: state(3)?,
            pcie_width_max: state(4)?,
            clock_event_reasons: row.get::<_, Option<i64>>(21)?.map(mask_from_sql),
            samples: None,
        },
    ))
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}

fn pick<T: Copy>(a: Option<T>, b: Option<T>, f: fn(T, T) -> T) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(f(a, b)),
        (a, b) => a.or(b),
    }
}

/// Readings that reported a measurement, their sum, min, max, and the value of
/// the hour's last reading (None when that reading did not report it).
#[derive(Clone, Debug, Default, PartialEq)]
struct Real {
    count: i64,
    sum: f64,
    min: Option<f64>,
    max: Option<f64>,
    last: Option<f64>,
}

impl Real {
    fn one(v: Option<f64>) -> Self {
        Self {
            count: i64::from(v.is_some()),
            sum: v.unwrap_or(0.0),
            min: v,
            max: v,
            last: v,
        }
    }
    fn merge(&mut self, o: &Self, newer: bool) {
        self.count += o.count;
        self.sum += o.sum;
        self.min = pick(self.min, o.min, f64::min);
        self.max = pick(self.max, o.max, f64::max);
        if newer {
            self.last = o.last;
        }
    }
    fn push(&self, out: &mut Vec<Value>) {
        out.extend([
            self.count.into(),
            self.sum.into(),
            self.min.into(),
            self.max.into(),
            self.last.into(),
        ]);
    }
    fn read(row: &Row<'_>, i: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            count: row.get(i)?,
            sum: row.get(i + 1)?,
            min: row.get(i + 2)?,
            max: row.get(i + 3)?,
            last: row.get(i + 4)?,
        })
    }
    fn matches(&self, o: &Self) -> bool {
        (self.count, self.min, self.max, self.last) == (o.count, o.min, o.max, o.last)
            && close(self.sum, o.sum)
    }
    fn mean(&self) -> Option<f64> {
        (self.count > 0).then(|| self.sum / self.count as f64)
    }
}

/// P-state and PCIe link: count, lowest, highest and last reported value.
#[derive(Clone, Debug, Default, PartialEq)]
struct State {
    count: i64,
    min: Option<i64>,
    max: Option<i64>,
    last: Option<i64>,
}

impl State {
    fn one(v: Option<i64>) -> Self {
        Self {
            count: i64::from(v.is_some()),
            min: v,
            max: v,
            last: v,
        }
    }
    fn merge(&mut self, o: &Self, newer: bool) {
        self.count += o.count;
        self.min = pick(self.min, o.min, i64::min);
        self.max = pick(self.max, o.max, i64::max);
        if newer {
            self.last = o.last;
        }
    }
    fn push(&self, out: &mut Vec<Value>) {
        out.extend([
            self.count.into(),
            self.min.into(),
            self.max.into(),
            self.last.into(),
        ]);
    }
    fn read(row: &Row<'_>, i: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            count: row.get(i)?,
            min: row.get(i + 1)?,
            max: row.get(i + 2)?,
            last: row.get(i + 3)?,
        })
    }
}

#[derive(Clone, Copy)]
enum Merge {
    Add,
    Min,
    Max,
    Last,
    Or,
}

/// One hourly rollup row kind. A single raw row is an hour of one reading;
/// hours merge exactly as the upsert does.
trait Hour: Sized + Clone + Debug {
    type Key: Ord + Clone + Debug + Into<Value> + FromSql;
    const JOB: &'static str;
    const RAW: &'static str;
    const TABLE: &'static str;
    const KEY: &'static str;
    /// Rollup columns after `bucket_ms` and the key, with their upsert rule.
    fn columns() -> Vec<(String, Merge)>;
    fn raw_columns() -> String;
    /// A raw row as (id, ts_ms, key, one-reading hour).
    fn raw(row: &Row<'_>) -> rusqlite::Result<(i64, i64, Self::Key, Self)>;
    /// Rollup row columns from `offset`, in `columns()` order.
    fn read(row: &Row<'_>, offset: usize) -> rusqlite::Result<Self>;
    fn push(&self, out: &mut Vec<Value>);
    /// (last_sample_ms, last_id): the newer reading wins `last` values. Rows
    /// read back from a rollup table carry ID 0, below every unrolled row.
    fn last(&self) -> (i64, i64);
    fn merge(&mut self, o: &Self);
    fn matches(&self, o: &Self) -> bool;
}

fn real_columns(columns: &mut Vec<(String, Merge)>, name: &str) {
    for (suffix, merge) in [
        ("count", Merge::Add),
        ("sum", Merge::Add),
        ("min", Merge::Min),
        ("max", Merge::Max),
        ("last", Merge::Last),
    ] {
        columns.push((format!("{name}_{suffix}"), merge));
    }
}

/// Per-GPU hourly summary of `gpu_details`.
#[derive(Clone, Debug)]
pub struct DetailHour {
    samples: i64,
    last_sample_ms: i64,
    last_id: i64,
    reals: [Real; 13],
    states: [State; 5],
    reasons_count: i64,
    reasons_any: i64,
    hw_slowdown_samples: i64,
    reasons_last: Option<i64>,
}

impl DetailHour {
    fn one(id: i64, d: &GpuDetail) -> Self {
        let mask = d.clock_event_reasons;
        Self {
            samples: 1,
            last_sample_ms: d.ts,
            last_id: id,
            reals: reals(d).map(Real::one),
            states: states(d).map(State::one),
            reasons_count: i64::from(mask.is_some()),
            reasons_any: mask.map_or(0, mask_to_sql),
            hw_slowdown_samples: i64::from(mask.is_some_and(|m| m & HW_SLOWDOWN_MASK != 0)),
            reasons_last: mask.map(mask_to_sql),
        }
    }

    /// The hour as one history point: means for utilization, temperature, power,
    /// fan, current clocks and encoder/decoder; the last reading's power limit,
    /// max clocks, P-state and PCIe link; every clock event reason seen.
    fn point(&self, bucket_ms: i64, index: u32) -> GpuDetail {
        let mean = |i: usize| self.reals[i].mean();
        let last = |i: usize| self.reals[i].last;
        let state = |i: usize| self.states[i].last.map(|v| v as u8);
        GpuDetail {
            ts: bucket_ms,
            index,
            utilization_percent: mean(0).unwrap_or_default(),
            temperature_c: mean(1).unwrap_or_default(),
            power_w: mean(2).unwrap_or_default(),
            power_limit_w: last(3),
            fan_percent: mean(4),
            clock_graphics_mhz: mean(5),
            clock_graphics_max_mhz: last(6),
            clock_sm_mhz: mean(7),
            clock_sm_max_mhz: last(8),
            clock_memory_mhz: mean(9),
            clock_memory_max_mhz: last(10),
            encoder_percent: mean(11),
            decoder_percent: mean(12),
            pstate: state(0),
            pcie_gen: state(1),
            pcie_gen_max: state(2),
            pcie_width: state(3),
            pcie_width_max: state(4),
            clock_event_reasons: (self.reasons_count > 0).then(|| mask_from_sql(self.reasons_any)),
            samples: Some(self.samples as u64),
        }
    }
}

impl Hour for DetailHour {
    type Key = u32;
    const JOB: &'static str = "gpu_details";
    const RAW: &'static str = "gpu_details";
    const TABLE: &'static str = "gpu_detail_hourly";
    const KEY: &'static str = "gpu_index";

    fn columns() -> Vec<(String, Merge)> {
        let mut columns = vec![
            ("samples".to_owned(), Merge::Add),
            ("last_sample_ms".to_owned(), Merge::Max),
        ];
        for name in REALS {
            real_columns(&mut columns, name);
        }
        for name in STATES {
            for (suffix, merge) in [
                ("count", Merge::Add),
                ("min", Merge::Min),
                ("max", Merge::Max),
                ("last", Merge::Last),
            ] {
                columns.push((format!("{name}_{suffix}"), merge));
            }
        }
        for (name, merge) in [
            ("clock_event_reasons_count", Merge::Add),
            ("clock_event_reasons_any", Merge::Or),
            ("hw_slowdown_samples", Merge::Add),
            ("clock_event_reasons_last", Merge::Last),
        ] {
            columns.push((name.into(), merge));
        }
        columns
    }

    fn raw_columns() -> String {
        detail_columns()
    }

    fn raw(row: &Row<'_>) -> rusqlite::Result<(i64, i64, u32, Self)> {
        let (id, d) = detail(row)?;
        Ok((id, d.ts, d.index, Self::one(id, &d)))
    }

    fn read(row: &Row<'_>, offset: usize) -> rusqlite::Result<Self> {
        let mut i = offset + 2;
        let mut reals: [Real; 13] = Default::default();
        for real in &mut reals {
            *real = Real::read(row, i)?;
            i += 5;
        }
        let mut states: [State; 5] = Default::default();
        for state in &mut states {
            *state = State::read(row, i)?;
            i += 4;
        }
        Ok(Self {
            samples: row.get(offset)?,
            last_sample_ms: row.get(offset + 1)?,
            last_id: 0,
            reals,
            states,
            reasons_count: row.get(i)?,
            reasons_any: row.get(i + 1)?,
            hw_slowdown_samples: row.get(i + 2)?,
            reasons_last: row.get(i + 3)?,
        })
    }

    fn push(&self, out: &mut Vec<Value>) {
        out.extend([self.samples.into(), self.last_sample_ms.into()]);
        for real in &self.reals {
            real.push(out);
        }
        for state in &self.states {
            state.push(out);
        }
        out.extend([
            self.reasons_count.into(),
            self.reasons_any.into(),
            self.hw_slowdown_samples.into(),
            self.reasons_last.into(),
        ]);
    }

    fn last(&self) -> (i64, i64) {
        (self.last_sample_ms, self.last_id)
    }

    fn merge(&mut self, o: &Self) {
        let newer = o.last() >= self.last();
        self.samples += o.samples;
        for (a, b) in self.reals.iter_mut().zip(&o.reals) {
            a.merge(b, newer);
        }
        for (a, b) in self.states.iter_mut().zip(&o.states) {
            a.merge(b, newer);
        }
        self.reasons_count += o.reasons_count;
        self.reasons_any |= o.reasons_any;
        self.hw_slowdown_samples += o.hw_slowdown_samples;
        if newer {
            (self.last_sample_ms, self.last_id) = o.last();
            self.reasons_last = o.reasons_last;
        }
    }

    fn matches(&self, o: &Self) -> bool {
        (
            self.samples,
            self.last_sample_ms,
            &self.states,
            self.reasons_count,
            self.reasons_any,
            self.hw_slowdown_samples,
            self.reasons_last,
        ) == (
            o.samples,
            o.last_sample_ms,
            &o.states,
            o.reasons_count,
            o.reasons_any,
            o.hw_slowdown_samples,
            o.reasons_last,
        ) && self.reals.iter().zip(&o.reals).all(|(a, b)| a.matches(b))
    }
}

/// Hourly per-process-name summary of `gpu_detail_processes`.
#[derive(Clone, Debug)]
pub struct ProcessHour {
    samples: i64,
    last_sample_ms: i64,
    last_id: i64,
    last_pid: i64,
    memory: Real,
}

impl Hour for ProcessHour {
    type Key = String;
    const JOB: &'static str = "gpu_processes";
    const RAW: &'static str = "gpu_detail_processes";
    const TABLE: &'static str = "gpu_process_hourly";
    const KEY: &'static str = "process_name";

    fn columns() -> Vec<(String, Merge)> {
        let mut columns = vec![
            ("samples".to_owned(), Merge::Add),
            ("last_sample_ms".to_owned(), Merge::Max),
            ("last_pid".to_owned(), Merge::Last),
        ];
        real_columns(&mut columns, "used_memory_mib");
        columns
    }

    fn raw_columns() -> String {
        PROCESS_COLUMNS.into()
    }

    fn raw(row: &Row<'_>) -> rusqlite::Result<(i64, i64, String, Self)> {
        let (id, ts): (i64, i64) = (row.get(0)?, row.get(1)?);
        Ok((
            id,
            ts,
            row.get(3)?,
            Self {
                samples: 1,
                last_sample_ms: ts,
                last_id: id,
                last_pid: row.get(2)?,
                memory: Real::one(row.get(4)?),
            },
        ))
    }

    fn read(row: &Row<'_>, offset: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            samples: row.get(offset)?,
            last_sample_ms: row.get(offset + 1)?,
            last_id: 0,
            last_pid: row.get(offset + 2)?,
            memory: Real::read(row, offset + 3)?,
        })
    }

    fn push(&self, out: &mut Vec<Value>) {
        out.extend([
            self.samples.into(),
            self.last_sample_ms.into(),
            self.last_pid.into(),
        ]);
        self.memory.push(out);
    }

    fn last(&self) -> (i64, i64) {
        (self.last_sample_ms, self.last_id)
    }

    fn merge(&mut self, o: &Self) {
        let newer = o.last() >= self.last();
        self.samples += o.samples;
        self.memory.merge(&o.memory, newer);
        if newer {
            (self.last_sample_ms, self.last_id) = o.last();
            self.last_pid = o.last_pid;
        }
    }

    fn matches(&self, o: &Self) -> bool {
        (self.samples, self.last_sample_ms, self.last_pid)
            == (o.samples, o.last_sample_ms, o.last_pid)
            && self.memory.matches(&o.memory)
    }
}

type Hours<H> = BTreeMap<(i64, <H as Hour>::Key), H>;
/// A raw row as (id, ts_ms, key, one-reading hour).
type Raw<H> = (i64, i64, <H as Hour>::Key, H);

fn raw_rows<H: Hour>(db: &Connection, sql: &str, value: i64) -> Result<Vec<Raw<H>>> {
    Ok(db
        .prepare_cached(sql)?
        .query_map([value], H::raw)?
        .collect::<rusqlite::Result<_>>()?)
}

fn group<H: Hour>(rows: Vec<Raw<H>>) -> Hours<H> {
    let mut hours = Hours::<H>::new();
    for (_, ts, key, hour) in rows {
        match hours.entry((floor(ts, HOUR_MS), key)) {
            std::collections::btree_map::Entry::Occupied(mut entry) => entry.get_mut().merge(&hour),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(hour);
            }
        }
    }
    hours
}

fn rollup_columns<H: Hour>() -> String {
    std::iter::once("bucket_ms".to_owned())
        .chain(std::iter::once(H::KEY.to_owned()))
        .chain(H::columns().into_iter().map(|(name, _)| name))
        .collect::<Vec<_>>()
        .join(",")
}

fn upsert<H: Hour>(db: &Connection, hours: Hours<H>) -> Result<()> {
    let columns = H::columns();
    let width = columns.len() + 2;
    // SET expressions all read the pre-update row. Later batches have higher
    // IDs, so an equal timestamp also takes the newer reading.
    let updates = columns
        .iter()
        .map(|(c, merge)| match merge {
            Merge::Add => format!("{c}={c}+excluded.{c}"),
            Merge::Min => format!("{c}=COALESCE(MIN({c},excluded.{c}),{c},excluded.{c})"),
            Merge::Max => format!("{c}=COALESCE(MAX({c},excluded.{c}),{c},excluded.{c})"),
            Merge::Last => format!(
                "{c}=CASE WHEN excluded.last_sample_ms>=last_sample_ms THEN excluded.{c} ELSE {c} END"
            ),
            Merge::Or => format!("{c}={c}|excluded.{c}"),
        })
        .collect::<Vec<_>>()
        .join(",");
    let hours: Vec<_> = hours.into_iter().collect();
    let tuple = format!("({})", vec!["?"; width].join(","));
    for chunk in hours.chunks(32_766 / width) {
        let mut values = Vec::<Value>::with_capacity(chunk.len() * width);
        for ((bucket, key), hour) in chunk {
            values.extend([Value::from(*bucket), key.clone().into()]);
            hour.push(&mut values);
        }
        db.prepare_cached(&format!(
            "INSERT INTO {}({}) VALUES {} ON CONFLICT(bucket_ms,{}) DO UPDATE SET {updates}",
            H::TABLE,
            rollup_columns::<H>(),
            vec![tuple.as_str(); chunk.len()].join(","),
            H::KEY,
        ))?
        .execute(params_from_iter(values))?;
    }
    Ok(())
}

/// Checkpoint rows in `gpu_detail_rollup_state`, with the contract of
/// `factory_db::rollup::{state, advance, mark_verified}`.
pub fn state(db: &Connection, job: &str) -> Result<Option<factory_db::rollup::State>> {
    Ok(db
        .query_row(
            "SELECT last_id,updated_at_ms,verified_at_ms FROM gpu_detail_rollup_state WHERE job=?1",
            [job],
            |r| {
                Ok(factory_db::rollup::State {
                    last_id: r.get(0)?,
                    updated_at_ms: r.get(1)?,
                    verified_at_ms: r.get(2)?,
                })
            },
        )
        .optional()?)
}

fn advance(db: &Connection, job: &str, last_id: i64, now_ms: i64) -> Result<()> {
    let changed = db.execute(
        "INSERT INTO gpu_detail_rollup_state(job,last_id,updated_at_ms) VALUES (?1,?2,?3)
         ON CONFLICT(job) DO UPDATE SET last_id=excluded.last_id,updated_at_ms=excluded.updated_at_ms
         WHERE excluded.last_id>=gpu_detail_rollup_state.last_id",
        params![job, last_id, now_ms],
    )?;
    ensure!(changed == 1, "{job} rollup checkpoint would move backwards");
    Ok(())
}

fn mark_verified(db: &Connection, job: &str, now_ms: i64) -> Result<()> {
    let changed = db.execute(
        "UPDATE gpu_detail_rollup_state SET verified_at_ms=?2,updated_at_ms=?2 WHERE job=?1",
        params![job, now_ms],
    )?;
    ensure!(changed == 1, "{job} rollup state missing");
    Ok(())
}

/// The verified checkpoint, or 0 (everything is raw) before publication.
fn verified_last(job: &str) -> String {
    format!(
        "COALESCE((SELECT last_id FROM gpu_detail_rollup_state WHERE job='{job}' AND verified_at_ms IS NOT NULL),0)"
    )
}

fn batch<H: Hour>(db: &mut Connection, now_ms: i64) -> Result<usize> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let state = state(&tx, H::JOB)?;
    let last = state.as_ref().map_or(0, |s| s.last_id);
    let rows = raw_rows::<H>(
        &tx,
        &format!(
            "SELECT {} FROM {} WHERE id>?1 ORDER BY id LIMIT {BATCH}",
            H::raw_columns(),
            H::RAW
        ),
        last,
    )?;
    let Some(&(end, ..)) = rows.last() else {
        if state.as_ref().is_none_or(|s| s.verified_at_ms.is_none()) {
            advance(&tx, H::JOB, last, now_ms)?;
            verify::<H>(&tx, last).with_context(|| format!("{} rollup verification", H::JOB))?;
            mark_verified(&tx, H::JOB, now_ms)?;
        }
        tx.commit()?;
        return Ok(0);
    };
    let count = rows.len();
    upsert(&tx, group(rows))?;
    advance(&tx, H::JOB, end, now_ms)?;
    tx.commit()?;
    Ok(count)
}

/// One `gpu_details` batch, or the one-time verification once caught up.
pub fn detail_batch(db: &mut Connection, now_ms: i64) -> Result<usize> {
    batch::<DetailHour>(db, now_ms)
}

/// One `gpu_detail_processes` batch, or the one-time verification once caught up.
pub fn process_batch(db: &mut Connection, now_ms: i64) -> Result<usize> {
    batch::<ProcessHour>(db, now_ms)
}

/// Every rollup row equals the raw rows at or below the checkpoint, from the
/// first whole hour of retained raw rows (pruning may have removed part of an
/// older hour). Returns the raw rows compared.
fn verify<H: Hour>(db: &Connection, last_id: i64) -> Result<usize> {
    let first: i64 = db.query_row(
        &format!("SELECT COALESCE(MIN(ts_ms),0) FROM {} WHERE id<=?1", H::RAW),
        [last_id],
        |r| r.get(0),
    )?;
    let from = ceil(first, HOUR_MS);
    let raw: Vec<_> = raw_rows::<H>(
        db,
        &format!(
            "SELECT {} FROM {} WHERE id<=?1 ORDER BY id",
            H::raw_columns(),
            H::RAW
        ),
        last_id,
    )?
    .into_iter()
    .filter(|(_, ts, ..)| *ts >= from)
    .collect();
    let compared = raw.len();
    let expected = group(raw);
    let mut actual = Hours::<H>::new();
    let mut statement = db.prepare(&format!(
        "SELECT {} FROM {} WHERE bucket_ms>=?1",
        rollup_columns::<H>(),
        H::TABLE
    ))?;
    let mut rows = statement.query([from])?;
    while let Some(row) = rows.next()? {
        actual.insert((row.get(0)?, row.get(1)?), H::read(row, 2)?);
    }
    ensure!(
        expected.len() == actual.len(),
        "{} raw {} hours, {} rollup rows",
        expected.len(),
        H::JOB,
        actual.len()
    );
    for (key, hour) in &expected {
        let row = actual
            .get(key)
            .with_context(|| format!("missing {} hour {key:?}", H::JOB))?;
        ensure!(
            row.matches(hour),
            "{} hour {key:?}: {row:?} != raw {hour:?}",
            H::JOB
        );
    }
    Ok(compared)
}

pub fn verify_details(db: &Connection, last_id: i64) -> Result<usize> {
    verify::<DetailHour>(db, last_id)
}

pub fn verify_processes(db: &Connection, last_id: i64) -> Result<usize> {
    verify::<ProcessHour>(db, last_id)
}

/// Seven-day raw deletion, restricted to each job's verified rolled-up IDs.
pub fn prune(db: &Connection, now_ms: i64) -> Result<usize> {
    let cutoff = now_ms - RETENTION_MS;
    let mut deleted = 0;
    for (table, job) in [
        (DetailHour::RAW, DetailHour::JOB),
        (ProcessHour::RAW, ProcessHour::JOB),
    ] {
        deleted += db.execute(
            &format!(
                "DELETE FROM {table} WHERE ts_ms<?1 AND id<={}",
                verified_last(job)
            ),
            [cutoff],
        )?;
    }
    Ok(deleted)
}

/// Raw readings at or after `since`, oldest first: one statement.
pub fn raw_history(db: &Connection, since: i64) -> Result<Vec<GpuDetail>> {
    Ok(db
        .prepare(&format!(
            "SELECT {} FROM gpu_details WHERE ts_ms>=?1 ORDER BY ts_ms,gpu_index,id",
            detail_columns()
        ))?
        .query_map([since], |r| Ok(detail(r)?.1))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Hourly points from the hour containing `since`, oldest first: verified
/// rollup rows merged with every reading above the verified checkpoint, so the
/// newest minutes and late rows are never missing. Two statements.
pub fn hourly_history(db: &Connection, since: i64) -> Result<Vec<GpuDetail>> {
    let first = floor(since, HOUR_MS);
    let job = DetailHour::JOB;
    let mut hours = Hours::<DetailHour>::new();
    let mut statement = db.prepare(&format!(
        "SELECT {} FROM gpu_detail_hourly WHERE bucket_ms>=?1 AND EXISTS(SELECT 1 FROM gpu_detail_rollup_state WHERE job='{job}' AND verified_at_ms IS NOT NULL)",
        rollup_columns::<DetailHour>()
    ))?;
    let mut rows = statement.query([first])?;
    while let Some(row) = rows.next()? {
        hours.insert((row.get(0)?, row.get(1)?), DetailHour::read(row, 2)?);
    }
    let tail = raw_rows::<DetailHour>(
        db,
        &format!(
            "SELECT {} FROM gpu_details WHERE id>{} AND ts_ms>=?1",
            detail_columns(),
            verified_last(job)
        ),
        first,
    )?;
    for (key, hour) in group(tail) {
        match hours.entry(key) {
            std::collections::btree_map::Entry::Occupied(mut entry) => entry.get_mut().merge(&hour),
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(hour);
            }
        }
    }
    Ok(hours
        .into_iter()
        .map(|((bucket, index), hour)| hour.point(bucket, index))
        .collect())
}

pub const OLDEST_SQL: &str = "SELECT MIN(ts_ms), (SELECT MIN(bucket_ms) FROM gpu_hourly), (SELECT MIN(ts_ms) FROM gpu_samples) FROM gpu_details";

/// Oldest raw extended reading still stored, and the oldest basic GPU sample
/// `/meter/gpu/history` can serve (hourly summary or raw sample): one statement.
pub fn oldest(db: &Connection) -> Result<(Option<i64>, Option<i64>)> {
    Ok(db.query_row(OLDEST_SQL, [], |r| {
        let (hourly, raw): (Option<i64>, Option<i64>) = (r.get(1)?, r.get(2)?);
        Ok((r.get(0)?, hourly.into_iter().chain(raw).min()))
    })?)
}
