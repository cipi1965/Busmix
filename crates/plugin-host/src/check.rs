//! Finds out what a file has and whether it works, in a program that ends after that.

use crate::{gui, plugin};
use busmix_plugin_link::{Kind, Plugin, Result};
use serde::Serialize;
use std::fs::File;
use std::io::Write;

const RATE: u32 = 48_000;

#[derive(Serialize)]
struct Found {
    plugin: Vec<Plugin>,
}

fn tell(plugins: Vec<Plugin>, mut output: File) -> Result<()> {
    let text = toml::to_string(&Found { plugin: plugins }).map_err(|e| e.to_string())?;
    output.write_all(text.as_bytes()).map_err(|e| e.to_string())
}

pub fn units(output: File) -> Result<()> {
    #[cfg(target_os = "macos")]
    let units = crate::unit::all();
    #[cfg(not(target_os = "macos"))]
    let units = vec![];
    tell(units, output)
}

pub fn check(kind: &str, what: &str, output: File) -> Result<()> {
    crate::guard::quiet();
    gui::prepare();
    let plugins = match kind {
        "vst3" => crate::vst3::list(what)?,
        #[cfg(target_os = "macos")]
        "audio-unit" => crate::unit::all().into_iter().filter(|p| p.id == what).collect(),
        "test" => {
            vec![Plugin {
                kind: Kind::Test,
                id: what.into(),
                name: what.into(),
                maker: String::new(),
                path: String::new(),
                version: String::new(),
            }]
        }
        _ => return Err(format!("no plugins are called {kind}")),
    };
    // one that works is enough: the others are of the same making
    if let Some(first) = plugins.first() {
        drop(plugin::load(1, first, RATE, None)?);
    }
    tell(plugins, output)
}

/// The class is a number in hexadecimal.
#[cfg(windows)]
pub fn asio(class: &str, mut output: File) -> Result<()> {
    crate::guard::quiet();
    let class = u128::from_str_radix(class, 16).map_err(|e| e.to_string())?;
    let text = toml::to_string(&busmix_asio::check(class)?).map_err(|e| e.to_string())?;
    output.write_all(text.as_bytes()).map_err(|e| e.to_string())
}
