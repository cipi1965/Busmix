//! Runs the mixer's plugins. The mixer starts it and talks to it through its input and output; it ends with the mixer.
//!
//!     busmix-plugins                              serves a mixer
//!     busmix-plugins --units                      the Audio Units the system knows, without starting them
//!     busmix-plugins --check <kind> <ID or file>  the plugins in it that work
//!     busmix-plugins --asio <class>               what an ASIO driver has, if it works (Windows)
#![cfg_attr(windows, windows_subsystem = "windows")]

mod check;
mod guard;
mod gui;
mod host;
mod lane;
mod plugin;
mod test;
#[cfg(target_os = "macos")]
mod unit;
mod vst3;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let output = guard::take_output();
    let result = match args[..] {
        [] => {
            host::serve(output);
            Ok(())
        }
        ["--units"] => check::units(output),
        ["--check", kind, what] => check::check(kind, what, output),
        #[cfg(windows)]
        ["--asio", class] => check::asio(class, output),
        _ => Err("this belongs to Busmix, which starts it".into()),
    };
    if let Err(e) = result {
        eprintln!("busmix-plugins: {e}");
        guard::end(1);
    }
    // plugins may crash in what they do at the end
    guard::end(0);
}
