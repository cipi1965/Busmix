//! Applications that use audio.

use super::virtual_usb;
use super::wasapi::{self, enumerator, id};
use super::{Handle, at};
use crate::{App, Hears, Listener, Result};
use std::collections::HashMap;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
use windows::core::Interface;

pub struct Process {
    parent: u32,
    name: String,
}

pub fn processes() -> HashMap<u32, Process> {
    let mut all = HashMap::new();
    let Ok(snapshot) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }).map(Handle) else { return all };
    let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
    let mut more = unsafe { Process32FirstW(snapshot.0, &mut entry) }.is_ok();
    while more {
        let end = entry.szExeFile.iter().position(|c| *c == 0).unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
        all.insert(entry.th32ProcessID, Process { parent: entry.th32ParentProcessID, name });
        more = unsafe { Process32NextW(snapshot.0, &mut entry) }.is_ok();
    }
    all
}

/// The first process of the application this one belongs to: browsers play from a process of their own.
fn root(all: &HashMap<u32, Process>, mut process: u32) -> u32 {
    for _ in 0..32 {
        let Some(p) = all.get(&process) else { break };
        match all.get(&p.parent) {
            Some(parent) if p.parent != process && parent.name.eq_ignore_ascii_case(&p.name) => process = p.parent,
            _ => break,
        }
    }
    process
}

/// What a process plays to an output, or records from an input
pub struct Session {
    pub process: u32,
    /// Or recording
    pub playing: bool,
    /// The device's ID
    pub endpoint: String,
    control: IAudioSessionControl2,
}

impl Session {
    /// Makes it quieter, apart from the volume that Windows shows for it.
    pub fn set_gain(&self, gain: f32) {
        let Ok(volume) = self.control.cast::<IChannelAudioVolume>() else { return };
        unsafe {
            for channel in 0..volume.GetChannelCount().unwrap_or(0) {
                if volume.GetChannelVolume(channel).is_ok_and(|now| (now - gain).abs() > 1e-4) {
                    let _ = volume.SetChannelVolume(channel, gain, std::ptr::null());
                }
            }
        }
    }
}

/// What all processes play or record, or only what they do with one device.
pub fn sessions(flow: EDataFlow, device: Option<&str>) -> Result<Vec<Session>> {
    let mut found = vec![];
    unsafe {
        let devices = enumerator()?.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE).map_err(at("EnumAudioEndpoints"))?;
        for i in 0..devices.GetCount().map_err(at("GetCount"))? {
            let Some((found_device, endpoint)) = devices.Item(i).ok().and_then(|d| id(&d).map(|id| (d, id))) else {
                continue;
            };
            if device.is_some_and(|d| d != endpoint) {
                continue;
            }
            let list = || {
                let manager: IAudioSessionManager2 = found_device.Activate(CLSCTX_ALL, None)?;
                manager.GetSessionEnumerator()
            };
            let Ok(list) = list() else { continue };
            for s in 0..list.GetCount().unwrap_or(0) {
                let session = || {
                    let control: IAudioSessionControl2 = list.GetSession(s)?.cast()?;
                    // it fails for system sounds, which belong to no process
                    let (process, playing) = (control.GetProcessId()?, control.GetState()? == AudioSessionStateActive);
                    windows::core::Result::Ok(Session { process, playing, endpoint: endpoint.clone(), control })
                };
                found.extend(session().ok().filter(|s| s.process != 0));
            }
        }
    }
    Ok(found)
}

/// A program's name without `.exe`.
pub fn app_name(app: &str) -> String {
    app.rsplit_once('.').map_or(app, |(name, _)| name).to_owned()
}

pub fn apps() -> Result<Vec<App>> {
    Ok(named(sessions(eRender, None)?.iter().map(|s| (s.process, s.playing))))
}

/// The applications that could record, also those that only play: a call may not have begun yet. `playing` is whether
/// they record now.
pub fn recorders() -> Result<Vec<App>> {
    let record = sessions(eCapture, None)?;
    let record = record.iter().map(|s| (s.process, s.playing));
    let others = sessions(eRender, None).unwrap_or_default();
    Ok(named(record.chain(others.iter().map(|s| (s.process, false)))))
}

/// Who records now, and which of these virtual microphones.
pub fn listeners(_hears: &[Hears], cables: &[String]) -> Vec<Listener> {
    let (all, ours) = (processes(), wasapi::own_endpoints().unwrap_or_default());
    let mut found: Vec<Listener> = vec![];
    let me = std::process::id();
    for s in sessions(eCapture, None).unwrap_or_default().iter().filter(|s| s.playing && s.process != me) {
        let Some(name) = all.get(&s.process).map(|p| &p.name) else { continue };
        let at = found.iter().position(|l| l.app.eq_ignore_ascii_case(name)).unwrap_or_else(|| {
            found.push(Listener { app: name.clone(), ..Default::default() });
            found.len() - 1
        });
        let endpoint = ours.iter().find(|e| e.id == s.endpoint);
        match endpoint.and_then(|e| cables.iter().find(|c| virtual_usb::belongs(e, c))) {
            Some(cable) if found[at].hears.contains(cable) => {}
            Some(cable) => found[at].hears.push(cable.clone()),
            None => found[at].others = true,
        }
    }
    found
}

/// The applications of these processes, each once. Those that do something come first.
fn named(processes_with: impl Iterator<Item = (u32, bool)>) -> Vec<App> {
    let all = processes();
    let mut apps: Vec<App> = vec![];
    for (process, playing) in processes_with {
        let Some(name) = all.get(&process).map(|p| &p.name) else { continue };
        match apps.iter_mut().find(|a| a.id.eq_ignore_ascii_case(name)) {
            Some(app) => app.playing |= playing,
            None => {
                apps.push(App { id: name.clone(), name: app_name(name), playing, regular: true });
            }
        }
    }
    apps.sort_by(|a, b| b.playing.cmp(&a.playing).then_with(|| a.id.cmp(&b.id)));
    apps
}

impl Process {
    fn belongs_to(&self, app: &str) -> bool {
        self.name.eq_ignore_ascii_case(app)
            || self.name.to_lowercase().strip_suffix(".exe") == Some(&app.to_lowercase())
    }
}

/// All that run of an application.
pub fn processes_of(app: &str) -> Vec<u32> {
    belonging_to(&processes(), app)
}
pub fn belonging_to(all: &HashMap<u32, Process>, app: &str) -> Vec<u32> {
    let me = std::process::id();
    all.iter().filter(|(id, p)| **id != me && p.belongs_to(app)).map(|(id, _)| *id).collect()
}

/// The process to record for an application: one that uses audio, if there are several.
pub fn find(app: &str) -> Option<u32> {
    let all = processes();
    let me = std::process::id();
    let is_app = |process: &u32| *process != me && all.get(process).is_some_and(|p| p.belongs_to(app));
    let mut playing = sessions(eRender, None).unwrap_or_default();
    playing.sort_by_key(|s| !s.playing);
    let with_audio = playing.into_iter().map(|s| s.process).find(is_app);
    with_audio.or_else(|| all.keys().copied().filter(|p| is_app(p)).min()).map(|p| root(&all, p))
}

pub fn watch(process: u32) -> Option<Handle> {
    unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, process) }.ok().map(Handle)
}
