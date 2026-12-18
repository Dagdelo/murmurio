//! Spike: which processes own audio sessions, and does Chrome get one session per tab?
//! Usage: audio-sessions [seconds]  (samples peaks every 250 ms, prints sessions that were ever audible)
use std::collections::BTreeMap;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::core::*;

fn exe_of(pid: u32) -> String {
    if pid == 0 { return "(system)".into(); }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return "?".into() };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if ok { String::from_utf16_lossy(&buf[..len as usize]) } else { "?".into() }
    }
}

struct Seen { device: String, pid: u32, exe: String, instance: String, state: i32, peak_max: f32, audible_ticks: u32 }

fn main() -> Result<()> {
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(5);
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let en: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let devices = en.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
        let mut seen: BTreeMap<String, Seen> = BTreeMap::new();
        let ticks = secs * 4;
        for _ in 0..ticks {
            for i in 0..devices.GetCount()? {
                let dev = devices.Item(i)?;
                let store = dev.OpenPropertyStore(STGM_READ)?;
                let name = store.GetValue(&PKEY_Device_FriendlyName)?.to_string();
                let mgr: IAudioSessionManager2 = dev.Activate(CLSCTX_ALL, None)?;
                let sessions = mgr.GetSessionEnumerator()?;
                for j in 0..sessions.GetCount()? {
                    let ctl = sessions.GetSession(j)?;
                    let ctl2: IAudioSessionControl2 = ctl.cast()?;
                    let pid = ctl2.GetProcessId().unwrap_or(0);
                    let inst = ctl2.GetSessionInstanceIdentifier()?.to_string()?;
                    let state = ctl.GetState()?.0;
                    let peak = ctl.cast::<IAudioMeterInformation>()?.GetPeakValue().unwrap_or(0.0);
                    let e = seen.entry(inst.clone()).or_insert_with(|| Seen {
                        device: name.clone(), pid, exe: exe_of(pid), instance: inst, state, peak_max: 0.0, audible_ticks: 0 });
                    e.state = state;
                    e.peak_max = e.peak_max.max(peak);
                    if peak > 0.001 { e.audible_ticks += 1; }
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(250));
        }
        println!("device\tpid\texe\tstate(0 inactive,1 active,2 expired)\tpeak_max\taudible_%\tinstance");
        for s in seen.values() {
            println!("{}\t{}\t{}\t{}\t{:.3}\t{}\t{}", s.device, s.pid, s.exe, s.state, s.peak_max,
                     s.audible_ticks * 100 / ticks as u32, s.instance);
        }
    }
    Ok(())
}
