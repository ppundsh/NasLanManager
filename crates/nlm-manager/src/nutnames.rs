//! Plain-language names for NUT variables, values and instant commands (as in
//! WinNUT-Client-RS's translations). Anything not listed is shown as NUT names it.

use crate::text::{tr, Lang};

/// Display name of a NUT variable.
pub fn var(key: &str, l: Lang) -> Option<&'static str> {
    let t = |a: &'static str, b: &'static str| Some(tr(l, a, b));
    match key {
        "battery.charge" => t("電池電量（%）", "Battery charge (%)"),
        "battery.charge.low" => t("電量低門檻（%）", "Low-battery level (%)"),
        "battery.charge.warning" => t("電量警告門檻（%）", "Battery warning level (%)"),
        "battery.charge.restart" => t("重新開機所需電量（%）", "Charge needed to restart (%)"),
        "battery.runtime" => t("剩餘時間（秒）", "Runtime (s)"),
        "battery.runtime.low" => t("剩餘時間偏低門檻（秒）", "Low runtime (s)"),
        "battery.voltage" => t("電池電壓（V）", "Battery voltage (V)"),
        "battery.voltage.nominal" => t("電池標稱電壓（V）", "Nominal battery voltage (V)"),
        "battery.type" => t("電池類型", "Battery type"),
        "battery.date" => t("電池更換日期", "Battery replaced"),
        "battery.mfr.date" => t("電池製造日期", "Battery made"),
        "battery.temperature" => t("電池溫度（°C）", "Battery temperature (°C)"),
        "battery.packs" => t("電池組數", "Battery packs"),
        "battery.packs.bad" => t("故障電池組", "Bad battery packs"),
        "battery.current" => t("電池電流（A）", "Battery current (A)"),
        "device.mfr" => t("裝置製造商", "Device manufacturer"),
        "device.model" => t("裝置型號", "Device model"),
        "device.serial" => t("裝置序號", "Device serial"),
        "device.type" => t("裝置類型", "Device type"),
        "driver.name" => t("驅動程式", "Driver"),
        "driver.version" => t("驅動程式版本", "Driver version"),
        "driver.version.internal" => t("驅動程式內部版本", "Driver internal version"),
        "driver.version.data" => t("驅動程式資料版本", "Driver data version"),
        "driver.version.usb" => t("USB 函式庫版本", "USB library version"),
        "driver.parameter.pollfreq" => t("完整輪詢間隔（秒）", "Full poll interval (s)"),
        "driver.parameter.pollinterval" => t("輪詢間隔（秒）", "Poll interval (s)"),
        "driver.parameter.port" => t("連接埠", "Port"),
        "driver.parameter.synchronous" => t("同步模式", "Synchronous mode"),
        "driver.parameter.vendorid" => t("USB 廠商 ID", "USB vendor ID"),
        "driver.parameter.productid" => t("USB 產品 ID", "USB product ID"),
        "driver.parameter.bus" => t("USB 匯流排", "USB bus"),
        "input.voltage" => t("輸入電壓（V）", "Input voltage (V)"),
        "input.voltage.nominal" => t("輸入標稱電壓（V）", "Nominal input voltage (V)"),
        "input.voltage.fault" => t("故障時輸入電壓（V）", "Input voltage at fault (V)"),
        "input.frequency" => t("輸入頻率（Hz）", "Input frequency (Hz)"),
        "input.frequency.nominal" => t("輸入標稱頻率（Hz）", "Nominal input frequency (Hz)"),
        "input.transfer.low" => t("低壓轉換點（V）", "Low transfer voltage (V)"),
        "input.transfer.high" => t("高壓轉換點（V）", "High transfer voltage (V)"),
        "input.transfer.reason" => t("最近轉換原因", "Last transfer reason"),
        "input.sensitivity" => t("輸入靈敏度", "Input sensitivity"),
        "output.voltage" => t("輸出電壓（V）", "Output voltage (V)"),
        "output.voltage.nominal" => t("輸出標稱電壓（V）", "Nominal output voltage (V)"),
        "output.frequency" => t("輸出頻率（Hz）", "Output frequency (Hz)"),
        "output.frequency.nominal" => t("輸出標稱頻率（Hz）", "Nominal output frequency (Hz)"),
        "output.current" => t("輸出電流（A）", "Output current (A)"),
        "ups.status" => t("狀態代碼", "Status"),
        "ups.load" => t("負載（%）", "Load (%)"),
        "ups.mfr" => t("製造商", "Manufacturer"),
        "ups.mfr.date" => t("製造日期", "Manufactured"),
        "ups.model" => t("型號", "Model"),
        "ups.serial" => t("序號", "Serial"),
        "ups.firmware" => t("韌體", "Firmware"),
        "ups.firmware.aux" => t("輔助韌體", "Auxiliary firmware"),
        "ups.productid" => t("USB 產品 ID", "USB product ID"),
        "ups.vendorid" => t("USB 廠商 ID", "USB vendor ID"),
        "ups.beeper.status" => t("蜂鳴器", "Beeper"),
        "ups.delay.shutdown" => t("關機延遲（秒）", "Shutdown delay (s)"),
        "ups.delay.start" => t("開機延遲（秒）", "Start delay (s)"),
        "ups.timer.reboot" => t("重新啟動倒數（秒）", "Reboot timer (s)"),
        "ups.timer.shutdown" => t("關機倒數（秒）", "Shutdown timer (s)"),
        "ups.timer.start" => t("開機倒數（秒）", "Start timer (s)"),
        "ups.test.result" => t("自我測試結果", "Self-test result"),
        "ups.test.interval" => t("自我測試間隔（秒）", "Self-test interval (s)"),
        "ups.realpower" => t("實功率（W）", "Real power (W)"),
        "ups.realpower.nominal" => t("額定實功率（W）", "Rated real power (W)"),
        "ups.power" => t("視在功率（VA）", "Apparent power (VA)"),
        "ups.power.nominal" => t("額定視在功率（VA）", "Rated apparent power (VA)"),
        "ups.temperature" => t("UPS 溫度（°C）", "UPS temperature (°C)"),
        "ups.type" => t("UPS 類型", "UPS type"),
        "ups.id" => t("UPS 識別名稱", "UPS id"),
        "ambient.temperature" => t("環境溫度（°C）", "Ambient temperature (°C)"),
        "ambient.humidity" => t("環境濕度（%）", "Ambient humidity (%)"),
        _ => None,
    }
}

/// A NUT value in plain words, where it is one of the well-known ones.
pub fn value(key: &str, raw: &str, l: Lang) -> String {
    if l == Lang::En {
        return raw.to_string();
    }
    let v = raw.trim();
    let out = match (key, v.to_ascii_lowercase().as_str()) {
        ("ups.beeper.status", "enabled") => "開啟",
        ("ups.beeper.status", "disabled") => "關閉",
        ("ups.beeper.status", "muted") => "靜音",
        ("battery.type", "pbac") => "鉛酸電池（PbAc）",
        ("battery.type", "li-ion") | ("battery.type", "liion") => "鋰離子電池",
        ("ups.test.result", "no test initiated") => "未執行",
        ("ups.test.result", "done and passed") => "通過",
        ("ups.test.result", "done and warning") => "警告",
        ("ups.test.result", "done and error") => "錯誤",
        ("ups.test.result", "aborted") => "已中止",
        ("ups.test.result", "in progress") => "進行中",
        ("input.transfer.reason", "input voltage out of range") => "輸入電壓超出範圍",
        ("input.transfer.reason", "input frequency out of range") => "輸入頻率超出範圍",
        ("input.transfer.reason", "no transfer yet") | ("input.transfer.reason", "no transfers yet") => "尚未轉換",
        ("input.transfer.reason", "high line voltage") => "市電電壓過高",
        ("input.transfer.reason", "low line voltage") => "市電電壓過低",
        ("input.sensitivity", "high") => "高",
        ("input.sensitivity", "medium") | ("input.sensitivity", "normal") => "中",
        ("input.sensitivity", "low") => "低",
        ("driver.parameter.synchronous", "auto") => "自動",
        ("driver.parameter.synchronous", "yes") => "是",
        ("driver.parameter.synchronous", "no") => "否",
        ("ups.status", _) => return format!("{v}（{}）", crate::text::ups_words(v, l).join("、")),
        _ => return raw.to_string(),
    };
    match l {
        Lang::Ja => crate::ja::get(out).unwrap_or(raw).to_string(),
        _ => out.to_string(),
    }
}

/// Button label of an instant command, and whether it acts on the power the PC gets (those
/// ask for a second click).
pub fn command(cmd: &str, l: Lang) -> (Option<&'static str>, bool) {
    let t = |a: &'static str, b: &'static str| Some(tr(l, a, b));
    match cmd {
        "beeper.enable" => (t("開啟蜂鳴器", "Beeper on"), false),
        "beeper.disable" => (t("關閉蜂鳴器", "Beeper off"), false),
        "beeper.mute" => (t("暫時靜音", "Mute beeper"), false),
        "beeper.toggle" => (t("切換蜂鳴器", "Toggle beeper"), false),
        "beeper.on" => (t("開啟蜂鳴器（舊名）", "Beeper on (old name)"), false),
        "beeper.off" => (t("關閉蜂鳴器（舊名）", "Beeper off (old name)"), false),
        "test.battery.start" => (t("電池測試", "Battery test"), false),
        "test.battery.start.quick" => (t("快速電池測試", "Quick battery test"), false),
        "test.battery.start.deep" => (t("完整電池測試", "Deep battery test"), true),
        "test.battery.stop" => (t("停止電池測試", "Stop battery test"), false),
        "test.panel.start" => (t("面板燈號測試", "Panel test"), false),
        "test.panel.stop" => (t("停止面板測試", "Stop panel test"), false),
        "test.failure.start" => (t("模擬停電", "Simulate power failure"), true),
        "test.failure.stop" => (t("停止模擬停電", "Stop simulated failure"), false),
        "calibrate.start" => (t("開始執行時間校正", "Start runtime calibration"), true),
        "calibrate.stop" => (t("停止校正", "Stop calibration"), false),
        "load.off" => (t("立即關閉輸出", "Turn output off"), true),
        "load.on" => (t("開啟輸出", "Turn output on"), false),
        "load.off.delay" => (t("延遲關閉輸出", "Turn output off (delayed)"), true),
        "load.on.delay" => (t("延遲開啟輸出", "Turn output on (delayed)"), false),
        "shutdown.return" => (t("關閉輸出，市電恢復後再開", "Off, back on with mains"), true),
        "shutdown.stayoff" => (t("關閉輸出並保持關閉", "Off and stay off"), true),
        "shutdown.stop" => (t("取消 UPS 關機", "Cancel UPS shutdown"), false),
        "shutdown.reboot" => (t("重新啟動輸出", "Restart output"), true),
        "shutdown.reboot.graceful" => (t("延遲後重新啟動輸出", "Restart output (delayed)"), true),
        "bypass.start" => (t("切換到旁路", "Switch to bypass"), true),
        "bypass.stop" => (t("結束旁路", "Leave bypass"), false),
        "reset.input.minmax" => (t("重設輸入極值", "Reset input min/max"), false),
        "reset.watchdog" => (t("重設看門狗", "Reset watchdog"), false),
        _ => (None, cmd.starts_with("load.off") || cmd.starts_with("shutdown.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert_eq!(var("battery.charge", Lang::Zh), Some("電池電量（%）"));
        assert_eq!(var("x.y", Lang::Zh), None);
        assert_eq!(value("ups.beeper.status", "disabled", Lang::Zh), "關閉");
        assert_eq!(value("ups.status", "OL", Lang::Zh), "OL（市電）");
        assert_eq!(value("x", "raw", Lang::Zh), "raw");
        assert_eq!(command("load.off", Lang::Zh), (Some("立即關閉輸出"), true));
        assert!(!command("beeper.disable", Lang::Zh).1);
        assert_eq!(command("shutdown.custom", Lang::Zh), (None, true));
    }
}
