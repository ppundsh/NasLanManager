//! The taskbar button's jump list (right-click): NAS disks and UPS at a glance, and an
//! emergency stop of a UPS shutdown. Items start `nlm-manager` with `--open nas|ups` or
//! `--cancel-shutdown`; the running manager gets those (see `tray::Action`).

use crate::text::{tr, Lang};
use nlm_core::nas::{NasLink, NasStatus};
use nlm_core::ups::{CountdownReason, StopAction, UpsLink, UpsStatus};

/// "NAS：4 顆硬碟正常 · 最高 39 °C", or what is wrong.
pub fn nas_line(l: Lang, st: Option<&NasStatus>) -> String {
    let Some(st) = st else {
        return tr(l, "NAS：等待服務…", "NAS: waiting for the service…").into();
    };
    match &st.link {
        NasLink::Off => tr(l, "NAS：未啟用監控", "NAS: not monitored").into(),
        NasLink::Connecting => tr(l, "NAS：連線中…", "NAS: connecting…").into(),
        NasLink::Failed(_) => tr(l, "NAS：無法連線", "NAS: not reachable").into(),
        NasLink::Connected => {
            let n = st.disks.len();
            let bad = st.disks.iter().filter(|d| !d.healthy()).count();
            let hottest = st
                .disks
                .iter()
                .filter_map(|d| d.temp_c)
                .fold(None, |m: Option<f64>, t| Some(m.map_or(t, |m| m.max(t))));
            match (bad, l) {
                (0, Lang::Zh) => match hottest {
                    Some(t) => format!("NAS：{n} 顆硬碟正常 · 最高 {t:.0} °C"),
                    None => format!("NAS：{n} 顆硬碟正常"),
                },
                (0, Lang::Ja) => match hottest {
                    Some(t) => format!("NAS：ディスク {n} 台 正常 · 最高 {t:.0} °C"),
                    None => format!("NAS：ディスク {n} 台 正常"),
                },
                (0, Lang::En) => match hottest {
                    Some(t) => format!("NAS: {n} disks OK · hottest {t:.0} °C"),
                    None => format!("NAS: {n} disks OK"),
                },
                (b, Lang::Zh) => format!("NAS：{b} 顆硬碟異常（共 {n} 顆）"),
                (b, Lang::Ja) => format!("NAS：ディスク {b} 台に異常（全 {n} 台）"),
                (b, Lang::En) => format!("NAS: {b} of {n} disks need attention"),
            }
        }
    }
}

/// One line per storage volume: "Volume 1：已用 84%，剩 443.6 GB / 2.7 TB" (connected only).
pub fn volume_lines(l: Lang, st: Option<&NasStatus>) -> Vec<String> {
    let Some(st) = st.filter(|s| s.link == NasLink::Connected) else {
        return Vec::new();
    };
    st.volumes
        .iter()
        .take(6)
        .map(|v| {
            let name = if v.name.is_empty() { "Volume" } else { v.name.as_str() };
            match (v.used_percent(), v.free_bytes, v.total_bytes) {
                (Some(p), Some(f), Some(t)) => {
                    let (f, t) = (nlm_core::nas::human_bytes(f), nlm_core::nas::human_bytes(t));
                    match l {
                        Lang::En => format!("{name}: {p:.0}% used, {f} free of {t}"),
                        Lang::Ja => format!("{name}：使用 {p:.0}%、空き {f} / {t}"),
                        Lang::Zh => format!("{name}：已用 {p:.0}%，剩 {f} / {t}"),
                    }
                }
                _ => match l {
                    Lang::En => format!("{name}: {}", v.status),
                    _ => format!("{name}：{}", v.status),
                },
            }
        })
        .collect()
}

/// "UPS：市電 · 電量 100% · 剩 28 分", the shutdown countdown, or what is wrong.
pub fn ups_line(l: Lang, st: Option<&UpsStatus>) -> String {
    let Some(st) = st else {
        return tr(l, "UPS：等待服務…", "UPS: waiting for the service…").into();
    };
    if let Some(c) = &st.countdown {
        let what = match c.action {
            StopAction::Shutdown => tr(l, "關機", "Shutdown"),
            StopAction::Hibernate => tr(l, "休眠", "Hibernate"),
            StopAction::Sleep => tr(l, "睡眠", "Sleep"),
        };
        let (m, s) = (c.remaining_secs / 60, c.remaining_secs % 60);
        return match (c.reason, l) {
            (CountdownReason::LowBattery, Lang::En) => format!("UPS: {what} in {m}:{s:02}"),
            (CountdownReason::LowBattery, _) => format!("UPS：{what}倒數 {m}:{s:02}"),
            (CountdownReason::LinkLost, Lang::Zh) => format!("停電期間失去 UPS 連線：{what}倒數 {m}:{s:02}"),
            (CountdownReason::LinkLost, Lang::En) => {
                format!("UPS connection lost during a power cut: {what} in {m}:{s:02}")
            }
            (CountdownReason::LinkLost, Lang::Ja) => {
                format!("停電中に UPS との接続が失われました：{what}まで {m}:{s:02}")
            }
        };
    }
    match &st.link {
        UpsLink::Off => tr(l, "UPS：未啟用監控", "UPS: not monitored").into(),
        UpsLink::Connecting => tr(l, "UPS：連線中…", "UPS: connecting…").into(),
        UpsLink::Failed(_) => tr(l, "UPS：無法連線", "UPS: not reachable").into(),
        UpsLink::Connected => {
            let Some(v) = &st.values else {
                return tr(l, "UPS：連線中…", "UPS: connecting…").into();
            };
            let source = if v.on_battery() {
                tr(l, "電池供電", "On battery")
            } else {
                tr(l, "市電", "On mains")
            };
            let mut parts = vec![source.to_string()];
            if let Some(c) = v.battery_charge {
                parts.push(match l {
                    Lang::En => format!("{c:.0}%"),
                    Lang::Ja => format!("充電 {c:.0}%"),
                    Lang::Zh => format!("電量 {c:.0}%"),
                });
            }
            if let Some((r, _)) = v.runtime() {
                let m = (r / 60.0).round();
                parts.push(match l {
                    Lang::En => format!("{m:.0} min left"),
                    Lang::Ja => format!("残り {m:.0} 分"),
                    Lang::Zh => format!("剩 {m:.0} 分"),
                });
            }
            let sep = if l == Lang::En { "UPS: " } else { "UPS：" };
            format!("{sep}{}", parts.join(" · "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nlm_core::nas::NasDisk;
    use nlm_core::ups::{Countdown, UpsValues};

    #[test]
    fn lines() {
        let mut nas = NasStatus {
            link: NasLink::Connected,
            ..Default::default()
        };
        for (h, t) in [("Good", 35.0), ("Good", 39.4)] {
            nas.disks.push(NasDisk {
                health: h.into(),
                temp_c: Some(t),
                ..Default::default()
            });
        }
        assert_eq!(nas_line(Lang::Zh, Some(&nas)), "NAS：2 顆硬碟正常 · 最高 39 °C");
        nas.disks[1].health = "Abnormal".into();
        assert_eq!(nas_line(Lang::Zh, Some(&nas)), "NAS：1 顆硬碟異常（共 2 顆）");
        nas.volumes.push(nlm_core::nas::NasVolume {
            name: "Volume 1".into(),
            status: "Ready".into(),
            total_bytes: Some(4_000_000_000_000),
            free_bytes: Some(1_000_000_000_000),
        });
        let v = volume_lines(Lang::Zh, Some(&nas));
        assert!(v[0].starts_with("Volume 1：已用 75%，剩 "), "{v:?}");
        let mut ups = UpsStatus {
            link: UpsLink::Connected,
            values: Some(UpsValues {
                status: "OL".into(),
                battery_charge: Some(100.0),
                battery_runtime: Some(1716.0),
                ..Default::default()
            }),
            ..Default::default()
        };
        assert_eq!(ups_line(Lang::Zh, Some(&ups)), "UPS：市電 · 電量 100% · 剩 29 分");
        ups.countdown = Some(Countdown {
            action: StopAction::Shutdown,
            remaining_secs: 95,
            reason: Default::default(),
            remaining_ms: 95_000,
        });
        assert_eq!(ups_line(Lang::Zh, Some(&ups)), "UPS：關機倒數 1:35");
        assert_eq!(ups_line(Lang::En, Some(&ups)), "UPS: Shutdown in 1:35");
        ups.countdown.as_mut().unwrap().reason = nlm_core::ups::CountdownReason::LinkLost;
        assert_eq!(ups_line(Lang::Zh, Some(&ups)), "停電期間失去 UPS 連線：關機倒數 1:35");
        assert_eq!(
            ups_line(Lang::En, Some(&ups)),
            "UPS connection lost during a power cut: Shutdown in 1:35"
        );
        assert_eq!(
            ups_line(Lang::Ja, Some(&ups)),
            "停電中に UPS との接続が失われました：シャットダウンまで 1:35"
        );
        assert_eq!(ups_line(Lang::En, None), "UPS: waiting for the service…");
    }
}
