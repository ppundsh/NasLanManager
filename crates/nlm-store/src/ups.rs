//! UPS history (table `ups_history`, schema v1).

use crate::{Result, Store};
use nlm_core::ups::{outages, UpsSample, UpsStats};
use rusqlite::{params, OptionalExtension};

impl Store {
    pub fn insert_ups_sample(&self, ups: &str, s: &UpsSample) -> Result<()> {
        self.conn().execute(
            "INSERT INTO ups_history (ts, ups, status, input_voltage, output_voltage, load_percent, battery_charge)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![s.ts, ups, s.status, s.input_voltage, s.output_voltage, s.load, s.charge],
        )?;
        Ok(())
    }

    /// Samples since `since`, oldest first, thinned to about `max` rows (status changes are
    /// always kept).
    pub fn ups_history(&self, since: i64, max: usize) -> Result<Vec<UpsSample>> {
        self.ups_history_between(since, i64::MAX, max)
    }

    /// Samples in [from, to], oldest first, thinned like [`Store::ups_history`].
    pub fn ups_history_between(&self, from: i64, to: i64, max: usize) -> Result<Vec<UpsSample>> {
        let mut st = self.conn().prepare(
            "SELECT ts, status, input_voltage, output_voltage, load_percent, battery_charge
             FROM ups_history WHERE ts >= ?1 AND ts <= ?2 ORDER BY ts, id",
        )?;
        let rows: Vec<UpsSample> = st
            .query_map([from, to], |r| {
                Ok(UpsSample {
                    ts: r.get(0)?,
                    status: r.get(1)?,
                    input_voltage: r.get(2)?,
                    output_voltage: r.get(3)?,
                    load: r.get(4)?,
                    charge: r.get(5)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        if rows.len() <= max.max(2) {
            return Ok(rows);
        }
        let step = rows.len().div_ceil(max.max(2));
        let last = rows.len() - 1;
        Ok(rows
            .iter()
            .enumerate()
            .filter(|(i, s)| i % step == 0 || *i == last || (*i > 0 && rows[i - 1].status != s.status))
            .map(|(_, s)| s.clone())
            .collect())
    }

    /// [`Store::ups_history_between`] plus the last sample before `from` when it is at most
    /// `lead` seconds older: a chart then starts its lines at its left edge (samples are
    /// stored only on a change or every 10 minutes) instead of at the first sample inside.
    pub fn ups_history_window(&self, from: i64, to: i64, max: usize, lead: i64) -> Result<Vec<UpsSample>> {
        let mut rows = self.ups_history_between(from, to, max)?;
        let before = self
            .conn()
            .query_row(
                "SELECT ts, status, input_voltage, output_voltage, load_percent, battery_charge
                 FROM ups_history WHERE ts < ?1 AND ts >= ?2 ORDER BY ts DESC, id DESC LIMIT 1",
                [from, from - lead],
                |r| {
                    Ok(UpsSample {
                        ts: r.get(0)?,
                        status: r.get(1)?,
                        input_voltage: r.get(2)?,
                        output_voltage: r.get(3)?,
                        load: r.get(4)?,
                        charge: r.get(5)?,
                    })
                },
            )
            .optional()?;
        if let Some(b) = before {
            rows.insert(0, b);
        }
        Ok(rows)
    }

    pub fn ups_stats(&self, since: i64) -> Result<UpsStats> {
        self.ups_stats_between(since, i64::MAX)
    }

    pub fn ups_stats_between(&self, from: i64, to: i64) -> Result<UpsStats> {
        let mut s = self.conn().query_row(
            "SELECT count(*), min(input_voltage), max(input_voltage), avg(input_voltage), max(load_percent),
                    avg(load_percent), min(battery_charge), avg(battery_charge) FROM ups_history
             WHERE ts >= ?1 AND ts <= ?2",
            [from, to],
            |r| {
                Ok(UpsStats {
                    samples: r.get::<_, i64>(0)? as u64,
                    min_input_voltage: r.get(1)?,
                    max_input_voltage: r.get(2)?,
                    avg_input_voltage: r.get(3)?,
                    max_load: r.get(4)?,
                    avg_load: r.get(5)?,
                    min_charge: r.get(6)?,
                    avg_charge: r.get(7)?,
                    outages: 0,
                    on_battery_secs: 0,
                })
            },
        )?;
        let all = self.ups_history_between(from, to, usize::MAX)?;
        (s.outages, s.on_battery_secs) = outages(&all);
        Ok(s)
    }

    /// Thins the samples older than `before` to one per `bucket` seconds (per UPS): the
    /// history charts past a week show no detail finer than that. A bucket whose samples
    /// all have the same status becomes one row at its first time with the average voltages,
    /// the highest load and the lowest charge (the worst of the period stays visible); a
    /// bucket with a status change is kept as it is, so outages and their lengths stay exact.
    /// Returns how many rows were removed.
    pub fn compact_ups_history(&self, before: i64, bucket: i64) -> Result<u64> {
        let bucket = bucket.max(1);
        type Row = (
            i64,
            i64,
            String,
            String,
            Option<f64>,
            Option<f64>,
            Option<f64>,
            Option<f64>,
        );
        let rows: Vec<Row> = {
            let mut st = self.conn().prepare(
                "SELECT id, ts, ups, status, input_voltage, output_voltage, load_percent, battery_charge
                 FROM ups_history WHERE ts < ?1 ORDER BY ups, ts, id",
            )?;
            let v = st
                .query_map([before], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                    ))
                })?
                .collect::<rusqlite::Result<_>>()?;
            v
        };
        let avg = |v: &[Option<f64>]| {
            let xs: Vec<f64> = v.iter().flatten().copied().collect();
            (!xs.is_empty()).then(|| xs.iter().sum::<f64>() / xs.len() as f64)
        };
        let fold = |v: &[Option<f64>], f: fn(f64, f64) -> f64| v.iter().flatten().copied().reduce(f);
        let tx = self.conn().unchecked_transaction()?;
        let mut removed = 0u64;
        let mut i = 0;
        while i < rows.len() {
            let key = (rows[i].2.as_str(), rows[i].1.div_euclid(bucket));
            let mut j = i + 1;
            while j < rows.len() && (rows[j].2.as_str(), rows[j].1.div_euclid(bucket)) == key {
                j += 1;
            }
            let group = &rows[i..j];
            if group.len() > 1 && group.iter().all(|r| r.3 == group[0].3) {
                let col = |f: fn(&Row) -> Option<f64>| group.iter().map(f).collect::<Vec<_>>();
                let (iv, ov) = (avg(&col(|r| r.4)), avg(&col(|r| r.5)));
                let load = fold(&col(|r| r.6), f64::max);
                let charge = fold(&col(|r| r.7), f64::min);
                tx.execute(
                    "UPDATE ups_history SET input_voltage = ?2, output_voltage = ?3, load_percent = ?4,
                     battery_charge = ?5 WHERE id = ?1",
                    params![group[0].0, iv, ov, load, charge],
                )?;
                for r in &group[1..] {
                    tx.execute("DELETE FROM ups_history WHERE id = ?1", [r.0])?;
                }
                removed += group.len() as u64 - 1;
            }
            i = j;
        }
        tx.commit()?;
        Ok(removed)
    }

    /// Removes samples older than `before`; returns how many.
    pub fn prune_ups_history(&self, before: i64) -> Result<u64> {
        Ok(self.conn().execute("DELETE FROM ups_history WHERE ts < ?1", [before])? as u64)
    }
}

#[cfg(test)]
mod tests {
    use crate::test_util::temp_dir;
    use crate::{Store, StoreKey};
    use nlm_core::ups::UpsSample;

    #[test]
    fn history_and_stats() {
        let tmp = temp_dir("ups");
        let s = Store::open(tmp.dir.join("t.db"), &StoreKey::generate().unwrap()).unwrap();
        for i in 0..100 {
            let status = if (40..50).contains(&i) { "OB" } else { "OL" };
            s.insert_ups_sample(
                "ups",
                &UpsSample {
                    ts: i * 10,
                    status: status.into(),
                    input_voltage: Some(if status == "OB" { 0.0 } else { 230.0 }),
                    output_voltage: Some(230.0),
                    load: Some(20.0 + i as f64 / 10.0),
                    charge: Some(100.0 - if i >= 40 { 10.0 } else { 0.0 }),
                },
            )
            .unwrap();
        }
        let h = s.ups_history(0, 20).unwrap();
        assert!(h.len() <= 25 && h.len() >= 20, "{}", h.len());
        assert!(
            h.iter().any(|x| x.ts == 400) && h.iter().any(|x| x.ts == 500),
            "status changes kept"
        );
        assert_eq!(h.last().unwrap().ts, 990);
        let st = s.ups_stats(0).unwrap();
        assert_eq!((st.samples, st.outages, st.on_battery_secs), (100, 1, 100));
        assert_eq!((st.min_input_voltage, st.min_charge), (Some(0.0), Some(90.0)));
        // Thinned to 150 s buckets: the two buckets with a status change (300–449 and
        // 450–599) stay whole; the others become one row each with the worst values.
        let before = s.ups_stats(0).unwrap();
        assert_eq!(s.compact_ups_history(1000, 150).unwrap(), 14 * 4 + 9);
        let h = s.ups_history(0, usize::MAX).unwrap();
        assert_eq!(h.len(), 35);
        let st = s.ups_stats(0).unwrap();
        assert_eq!(
            (st.outages, st.on_battery_secs),
            (before.outages, before.on_battery_secs)
        );
        assert_eq!(st.max_load, before.max_load);
        assert_eq!(st.min_charge, before.min_charge);
        assert_eq!(h.iter().find(|x| x.ts == 0).and_then(|x| x.load), Some(21.4));
        assert_eq!(s.compact_ups_history(1000, 150).unwrap(), 0, "already thinned");
        assert_eq!(s.ups_history_between(100, 299, 50).unwrap().len(), 1);
        // The window adds the sample just before it (if recent enough).
        let w = s.ups_history_window(310, 320, 50, 60).unwrap();
        assert_eq!(w.iter().map(|x| x.ts).collect::<Vec<_>>(), vec![300, 310, 320]);
        assert_eq!(s.ups_history_window(310, 320, 50, 5).unwrap().len(), 2);
        assert_eq!(s.prune_ups_history(500).unwrap(), 22);
        assert_eq!(s.ups_stats(0).unwrap().samples, 13);
    }
}
