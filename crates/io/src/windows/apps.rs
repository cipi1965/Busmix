//! Applications that use audio.

use super::wasapi::enumerator;
use super::{Handle, at};
use crate::{App, Result};
use std::collections::HashMap;
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::CLSCTX_ALL;
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};
use windows::core::Interface;

struct Process {
    parent: u32,
    name: String,
}

fn processes() -> HashMap<u32, Process> {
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

/// Processes with an audio session, and whether they're playing.
fn sessions() -> Result<Vec<(u32, bool)>> {
    let mut found = vec![];
    unsafe {
        let devices =
            enumerator()?.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE).map_err(at("EnumAudioEndpoints"))?;
        for i in 0..devices.GetCount().map_err(at("GetCount"))? {
            let list = || {
                let manager: IAudioSessionManager2 = devices.Item(i)?.Activate(CLSCTX_ALL, None)?;
                manager.GetSessionEnumerator()
            };
            let Ok(list) = list() else { continue };
            for s in 0..list.GetCount().unwrap_or(0) {
                let session = || {
                    let session: IAudioSessionControl2 = list.GetSession(s)?.cast()?;
                    // it fails for system sounds, which belong to no process
                    windows::core::Result::Ok((session.GetProcessId()?, session.GetState()? == AudioSessionStateActive))
                };
                found.extend(session().ok().filter(|(process, _)| *process != 0));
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
    let all = processes();
    let mut apps: Vec<App> = vec![];
    for (process, playing) in sessions()? {
        let Some(name) = all.get(&process).map(|p| &p.name) else { continue };
        match apps.iter_mut().find(|a| a.id.eq_ignore_ascii_case(name)) {
            Some(app) => app.playing |= playing,
            None => {
                apps.push(App { id: name.clone(), name: app_name(name), playing, regular: true });
            }
        }
    }
    apps.sort_by(|a, b| b.playing.cmp(&a.playing).then_with(|| a.id.cmp(&b.id)));
    Ok(apps)
}

/// The process to record for an application: one that uses audio, if there are several.
pub fn find(app: &str) -> Option<u32> {
    let all = processes();
    let me = std::process::id();
    let is_app = |process: &u32| {
        *process != me
            && all.get(process).is_some_and(|p| {
                p.name.eq_ignore_ascii_case(app)
                    || p.name.to_lowercase().strip_suffix(".exe") == Some(&app.to_lowercase())
            })
    };
    let mut playing = sessions().unwrap_or_default();
    playing.sort_by_key(|(_, active)| !active);
    let with_audio = playing.into_iter().map(|(process, _)| process).find(is_app);
    with_audio.or_else(|| all.keys().copied().filter(|p| is_app(p)).min()).map(|p| root(&all, p))
}

pub fn watch(process: u32) -> Option<Handle> {
    unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, process) }.ok().map(Handle)
}
