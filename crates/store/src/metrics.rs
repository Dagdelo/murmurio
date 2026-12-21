use crate::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

const MINUTE: i64 = 60_000;
const HOUR: i64 = 60 * MINUTE;
type Series = (Metric, SourceClass, Option<Profile>);

#[derive(Serialize, Deserialize, Default)]
struct Histogram {
    counts: BTreeMap<u16, i64>,
    count: i64,
    missing: i64,
    sum: f64,
    min: Option<f64>,
    max: Option<f64>,
    latest: Option<(i64, f64)>,
}

fn scale(metric: Metric) -> f64 {
    match metric {
        Metric::Rtf => 0.001,
        Metric::Cpu | Metric::Gpu | Metric::Coverage => 0.01,
        _ => 1.,
    }
}

impl Histogram {
    fn add(&mut self, metric: Metric, at: i64, value: Option<f64>) {
        let Some(value) = value else {
            self.missing += 1;
            return;
        };
        let bucket = if value == 0. {
            0
        } else {
            let i = (value / scale(metric)).log(1.05).ceil().clamp(0., 1023.);
            1 + i as u16
        };
        *self.counts.entry(bucket).or_default() += 1;
        self.count += 1;
        self.sum += value;
        self.min = Some(self.min.unwrap_or(value).min(value));
        self.max = Some(self.max.unwrap_or(value).max(value));
        if self.latest.is_none_or(|(last, _)| last <= at) {
            self.latest = Some((at, value));
        }
    }

    fn merge(&mut self, other: Self) {
        for (bucket, n) in other.counts {
            *self.counts.entry(bucket).or_default() += n;
        }
        self.count += other.count;
        self.missing += other.missing;
        self.sum += other.sum;
        if let Some(max) = other.max {
            self.max = Some(self.max.unwrap_or(max).max(max));
        }
        if let Some(min) = other.min {
            self.min = Some(self.min.unwrap_or(min).min(min));
        }
        if other.latest.map(|v| v.0) > self.latest.map(|v| v.0) {
            self.latest = other.latest;
        }
    }

    fn percentile(&self, metric: Metric, percent: i64) -> Option<f64> {
        let mut rank = (self.count * percent + 99) / 100;
        for (&bucket, &n) in &self.counts {
            rank -= n;
            if rank <= 0 {
                return match bucket {
                    0 => Some(0.),
                    1024 => self.max,
                    b => Some((scale(metric) * 1.05_f64.powi(i32::from(b) - 1)).min(self.max?)),
                };
            }
        }
        None
    }
}

#[derive(Default)]
struct Window {
    hist: Histogram,
    raw: Vec<f64>,
    estimated: bool,
}

pub(super) fn insert(tx: &Connection, sample: &Sample) -> Result<()> {
    let floor: i64 = tx.query_row("SELECT raw_floor FROM meta", [], |r| r.get(0))?;
    ensure!(sample.at_ms >= floor, "metric expired");
    let day = sample.at_ms / DAY;
    let mut series = serde_json::to_string(&(sample.metric, sample.class, sample.profile))?;
    let known: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM dimensions WHERE day=?1 AND series=?2)",
        params![day, series],
        |r| r.get(0),
    )?;
    if !known {
        // Reserve one unprofiled series per metric and source class (17 * 3).
        if tx.query_row(
            "SELECT count(*)>=77 FROM dimensions WHERE day=?1",
            [day],
            |r| r.get::<_, bool>(0),
        )? {
            series = serde_json::to_string(&(sample.metric, sample.class, None::<Profile>))?;
        }
        tx.execute(
            "INSERT OR IGNORE INTO dimensions VALUES(?1,?2)",
            params![day, series],
        )?;
    }
    let id = Sha256::digest(sample.id.as_bytes());
    if tx.execute(
        "INSERT OR IGNORE INTO samples VALUES(?1,?2,?3,?4)",
        params![id.as_slice(), sample.at_ms, series, sample.value],
    )? == 0
    {
        let same: bool = tx.query_row(
            "SELECT at_ms=?2 AND series=?3 AND value IS ?4 FROM samples WHERE id=?1",
            params![id.as_slice(), sample.at_ms, series, sample.value],
            |r| r.get(0),
        )?;
        ensure!(same, "conflicting sample");
    }

    Ok(())
}

impl Store {
    pub fn record(&mut self, sample: &Sample) -> Result<()> {
        self.available()?;
        ensure!(
            (1..=256).contains(&sample.id.len())
                && sample.at_ms >= 0
                && sample.value.is_none_or(|v| (0.0..=1e18).contains(&v)),
            "invalid metric"
        );
        let tx = self.db.transaction()?;
        insert(&tx, sample)?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn age_metrics(&mut self, now: i64, pressure: bool) -> Result<()> {
        let cutoff = |age: i64, unit: i64| (now - age * DAY).max(0) / unit * unit;
        let five = 5 * MINUTE;
        let hourly = cutoff(7, HOUR);
        let daily = cutoff(30, DAY);
        let oldest = cutoff(365, DAY);
        let width = |at| {
            if at < daily {
                DAY
            } else if at < hourly {
                HOUR
            } else {
                five
            }
        };
        let tx = self.db.transaction()?;
        // Keep exact samples for one day, or a shorter tail under pressure.
        let keep = if pressure { 65_536 } else { 500_000 };
        let excess = tx
            .query_row(
                "SELECT at_ms FROM samples ORDER BY at_ms DESC LIMIT 1 OFFSET ?1",
                [keep],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
            .unwrap_or(-1);
        let raw = cutoff(1, five).max(excess.saturating_add(1));
        let mut bins = BTreeMap::<(i64, i64, String), Histogram>::new();
        let mut floor = 0;
        {
            let mut stmt = tx.prepare(
                "SELECT at_ms,series,value FROM samples WHERE at_ms<?1
                ORDER BY at_ms,rowid LIMIT 8192",
            )?;
            let mut rows = stmt.query([raw])?;
            while let Some(r) = rows.next()? {
                let at: i64 = r.get(0)?;
                floor = at + 1;
                if at < oldest {
                    continue;
                }
                let series: String = r.get(1)?;
                let (metric, _, _): Series = serde_json::from_str(&series)?;
                let w = width(at);
                bins.entry((at / w * w, w / MINUTE, series))
                    .or_default()
                    .add(metric, at, r.get(2)?);
            }
        }
        tx.execute(
            "DELETE FROM samples WHERE rowid IN (SELECT rowid FROM samples WHERE at_ms<?1
            ORDER BY at_ms,rowid LIMIT 8192)",
            [raw],
        )?;
        tx.execute(
            "UPDATE meta SET raw_floor=max(raw_floor,?1)",
            [floor.max(cutoff(1, five))],
        )?;
        tx.execute("DELETE FROM dimensions WHERE day<?1", [raw / DAY])?;

        for (minutes, before) in [(5, hourly), (60, daily), (1440, oldest)] {
            let mut stmt = tx.prepare(
                "SELECT at_ms,series,histogram FROM rollups WHERE minutes=?1
                AND at_ms<?2 ORDER BY at_ms,rowid LIMIT 512",
            )?;
            let mut rows = stmt.query([minutes, before])?;
            while let Some(r) = rows.next()? {
                let at: i64 = r.get(0)?;
                if at < oldest {
                    continue;
                }
                let w = width(at);
                let hist = serde_json::from_str(&r.get::<_, String>(2)?)?;
                bins.entry((at / w * w, w / MINUTE, r.get(1)?))
                    .or_default()
                    .merge(hist);
            }
            tx.execute(
                "DELETE FROM rollups WHERE rowid IN (SELECT rowid FROM rollups WHERE minutes=?1
                AND at_ms<?2 ORDER BY at_ms,rowid LIMIT 512)",
                [minutes, before],
            )?;
        }
        {
            let mut get = tx.prepare(
                "SELECT histogram FROM rollups WHERE at_ms=?1 AND minutes=?2 AND series=?3",
            )?;
            let mut put = tx.prepare("INSERT OR REPLACE INTO rollups VALUES(?1,?2,?3,?4)")?;
            for ((at, minutes, series), mut hist) in bins {
                if let Some(previous) = get
                    .query_row(params![at, minutes, series], |r| r.get::<_, String>(0))
                    .optional()?
                {
                    hist.merge(serde_json::from_str(&previous)?);
                }
                put.execute(params![at, minutes, series, serde_json::to_string(&hist)?])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn metrics(&self, query: &MetricQuery) -> Result<Vec<Bin>> {
        self.available()?;
        let (from, to, minutes) = (query.from_ms, query.to_ms, query.bin_minutes);
        ensure!(
            from >= 0
                && to > from
                && to - from <= 366 * DAY
                && (1..=1440).contains(&minutes)
                && (to - from) / (minutes * MINUTE) <= 10_000,
            "invalid metrics window"
        );
        let start = Instant::now();
        let mut bins = BTreeMap::<(i64, i64, Series), Window>::new();
        let mut stmt = self.db.prepare(
            "SELECT at_ms,minutes,series,histogram FROM rollups
            WHERE at_ms>=?1 AND at_ms<?2 ORDER BY at_ms",
        )?;
        let mut rows = stmt.query(params![from, to])?;
        while let Some(r) = rows.next()? {
            let at: i64 = r.get(0)?;
            let source: i64 = r.get(1)?;
            let width = if minutes % source == 0 {
                minutes
            } else {
                source
            };
            let key = serde_json::from_str(&r.get::<_, String>(2)?)?;
            let bin = bins
                .entry((at / (width * MINUTE) * (width * MINUTE), width, key))
                .or_default();
            bin.hist
                .merge(serde_json::from_str(&r.get::<_, String>(3)?)?);
            bin.estimated = true;
            ensure!(
                bins.len() <= 16384 && start.elapsed() < Duration::from_secs(2),
                "narrow metrics window"
            );
        }
        let mut stmt = self.db.prepare(
            "SELECT at_ms,series,value FROM samples
            WHERE at_ms>=?1 AND at_ms<?2 ORDER BY at_ms",
        )?;
        let mut rows = stmt.query(params![from, to])?;
        let mut series_cache = BTreeMap::<String, Series>::new();
        let mut samples = 0;
        while let Some(r) = rows.next()? {
            samples += 1;
            if samples % 1024 == 0 {
                ensure!(
                    start.elapsed() < Duration::from_secs(2),
                    "narrow metrics window"
                );
            }
            let at: i64 = r.get(0)?;
            let encoded = r.get_ref(1)?.as_str()?;
            let key = match series_cache.get(encoded) {
                Some(key) => *key,
                None => {
                    let key: Series = serde_json::from_str(encoded)?;
                    series_cache.insert(encoded.to_owned(), key);
                    key
                }
            };
            let bin = bins
                .entry((at / (minutes * MINUTE) * (minutes * MINUTE), minutes, key))
                .or_default();
            let value: Option<f64> = r.get(2)?;
            bin.hist.add(key.0, at, value);
            if samples > 500_000 {
                bin.estimated = true;
            }
            if !bin.estimated
                && let Some(v) = value
            {
                bin.raw.push(v);
            }
            ensure!(bins.len() <= 16384, "narrow metrics window");
        }
        Ok(bins
            .into_iter()
            .map(|((at_ms, bin_minutes, (metric, class, profile)), mut b)| {
                b.raw.sort_unstable_by(f64::total_cmp);
                let percentile = |p: i64| {
                    if b.estimated {
                        b.hist.percentile(metric, p)
                    } else if b.hist.count > 0 {
                        Some(b.raw[((b.hist.count * p - 1) / 100) as usize])
                    } else {
                        None
                    }
                };
                Bin {
                    at_ms,
                    bin_minutes,
                    metric,
                    class,
                    profile,
                    count: b.hist.count,
                    missing: b.hist.missing,
                    p50: percentile(50),
                    p95: percentile(95),
                    max: b.hist.max,
                    latest: b.hist.latest.map(|v| v.1),
                    estimated: b.estimated,
                }
            })
            .collect())
    }
}
