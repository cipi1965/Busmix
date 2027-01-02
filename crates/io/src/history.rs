//! Undo: what each step changed in the setup, and nothing else. What a controller has changed since stays.

use crate::Result;
use crate::config::Config;
use std::collections::VecDeque;
use toml::{Table, Value};

/// The steps that are kept
const MOST: usize = 100;
/// What has IDs in the setup, and what its order is called here
const LISTS: [(&str, &str); 3] = [("input", "inputs"), ("bus", "buses"), ("scene", "scenes")];

/// A place in the setup, and what was and is there
#[derive(Clone, Debug)]
struct Edit {
    path: Vec<String>,
    before: Option<Value>,
    after: Option<Value>,
}

#[derive(Clone, Debug)]
struct Step {
    /// For people, such as "Level of Music"
    name: String,
    edits: Vec<Edit>,
}

#[derive(Default)]
pub(crate) struct History {
    done: VecDeque<Step>,
    undone: Vec<Step>,
    /// The setup when what's being done now began
    pub began: Option<Config>,
}

/// The setup with strips and scenes by their IDs, and the order of those beside them.
fn by_id(config: &Config) -> Result<Table> {
    let mut all = Table::try_from(config).map_err(|e| e.to_string())?;
    for (list, order) in LISTS {
        let Some(Value::Array(items)) = all.remove(list) else { continue };
        let (mut table, mut ids) = (Table::new(), vec![]);
        for item in items {
            let Some(id) = item.get("id").and_then(Value::as_str).map(str::to_owned) else { continue };
            ids.push(Value::String(id.clone()));
            table.insert(id, item);
        }
        all.insert(list.into(), Value::Table(table));
        all.insert(order.into(), Value::Array(ids));
    }
    Ok(all)
}
fn config(mut all: Table) -> Result<Config> {
    for (list, order) in LISTS {
        let Some(Value::Table(mut items)) = all.remove(list) else { continue };
        let Some(Value::Array(ids)) = all.remove(order) else { continue };
        let mut sorted: Vec<_> = ids.iter().filter_map(|id| items.remove(id.as_str()?)).collect();
        // others added these since
        sorted.extend(items.into_iter().map(|(_, item)| item));
        if !sorted.is_empty() {
            all.insert(list.into(), Value::Array(sorted));
        }
    }
    all.try_into().map_err(|e| e.to_string())
}

/// Whether both are the same to a person who can't see what's in a plugin.
fn same(name: &str, a: &Value, b: &Value) -> bool {
    let without = |all: &Value| {
        let mut all = all.clone();
        let plugins = all.as_array_mut().into_iter().flatten().filter_map(Value::as_table_mut);
        plugins.for_each(|p| drop(p.remove("state")));
        all
    };
    a == b || name == "plugin" && without(a) == without(b)
}

fn compare(before: &Table, after: &Table, path: &mut Vec<String>, edits: &mut Vec<Edit>) {
    let new = after.keys().filter(|k| !before.contains_key(*k));
    for key in before.keys().chain(new) {
        path.push(key.clone());
        match (before.get(key), after.get(key)) {
            (Some(Value::Table(a)), Some(Value::Table(b))) => compare(a, b, path, edits),
            (Some(a), Some(b)) if same(key, a, b) => {}
            (a, b) => edits.push(Edit { path: path.clone(), before: a.cloned(), after: b.cloned() }),
        }
        path.pop();
    }
}

fn put(all: &mut Table, path: &[String], value: Option<Value>) {
    let [first, rest @ ..] = path else { return };
    if rest.is_empty() {
        match value {
            Some(value) => drop(all.insert(first.clone(), value)),
            None => drop(all.remove(first)),
        }
    } else if all.contains_key(first) || value.is_some() {
        let inner = all.entry(first.clone()).or_insert_with(|| Value::Table(Table::new()));
        if let Value::Table(inner) = inner {
            put(inner, rest, value);
        }
    }
}

/// What the edits are, by the most important one
fn describe(edits: &[Edit], before: &Config, after: &Config) -> String {
    let name = |id: &str| {
        let of = |c: &Config| {
            let inputs = c.inputs.iter().map(|i| (&i.id, &i.name));
            let all = inputs.chain(c.buses.iter().map(|b| (&b.id, &b.name)));
            all.chain(c.scenes.iter().map(|s| (&s.id, &s.name))).find(|(i, _)| *i == id).map(|(_, n)| n.clone())
        };
        of(after).or_else(|| of(before)).unwrap_or_default()
    };
    let whole = edits.iter().find(|e| e.path.len() == 2 && LISTS.iter().any(|(list, _)| *list == e.path[0]));
    if let Some(edit) = whole {
        let name = name(&edit.path[1]);
        let name = if edit.path[0] == "scene" { format!("scene {name}") } else { name };
        return if edit.before.is_none() { format!("Add {name}") } else { format!("Remove {name}") };
    }
    let Some(edit) = edits.first() else { return String::new() };
    let path: Vec<&str> = edit.path.iter().map(String::as_str).collect();
    match path[..] {
        ["scene", id, ..] => format!("Scene {}", name(id)),
        ["input" | "bus", id, field, ..] => {
            let name = name(id);
            let what = match field {
                "mute" => return format!("Mute {name}"),
                "solo" => return format!("Solo {name}"),
                "to" | "levels" => return format!("Where {name} goes"),
                "gain" => "Level",
                "name" => "Name",
                "grids" | "mixes" | "outputs" | "matrix" | "adaptive" | "channels" => "Channels",
                "noise" => "Noise removal",
                "gate" => "Gate",
                "equalizer" => "Equalizer",
                "compressor" => "Compressor",
                "ducking" => "Ducking",
                "limiter" => "Limiter",
                "delay" => "Delay",
                "insert" => "Insert",
                "plugin" => "Plugins",
                "source" => "Sources",
                "loudness_target" => "Loudness target",
                "device" => "Device",
                "recorder" => "Format",
                "heard_by" => "Applications",
                _ => "Settings",
            };
            format!("{what} of {name}")
        }
        ["sound", "main", ..] => "Main output".into(),
        ["sound", "microphone", ..] => "Microphone for all other applications".into(),
        ["sound", "output", ..] => "Keep Busmix as the output".into(),
        ["sound", "volume_buttons", ..] => "Volume buttons".into(),
        ["sound", ..] => "Sample rate and buffer".into(),
        ["faders", ..] => "Range of faders".into(),
        ["vban", ..] => "Port for VBAN".into(),
        ["control" | "midi", ..] => "Keys and MIDI".into(),
        _ => "Order".into(),
    }
}

impl History {
    /// Remembers what changed between the two. Without a name, it's called what it is.
    pub fn add(&mut self, before: &Config, after: &Config, name: Option<String>) -> Result<()> {
        let mut edits = vec![];
        compare(&by_id(before)?, &by_id(after)?, &mut vec![], &mut edits);
        if edits.is_empty() {
            return Ok(());
        }
        let name = name.unwrap_or_else(|| describe(&edits, before, after));
        self.undone.clear();
        self.done.push_back(Step { name, edits });
        if self.done.len() > MOST {
            self.done.pop_front();
        }
        Ok(())
    }
    /// What undoing and redoing would be about
    pub fn names(&self) -> [Option<String>; 2] {
        [self.done.back(), self.undone.last()].map(|s| s.map(|s| s.name.clone()))
    }
    /// The setup without the last step, or with the last one that was undone.
    pub fn back(&mut self, now: &Config, redo: bool) -> Result<Option<Config>> {
        let step = if redo { self.undone.pop() } else { self.done.pop_back() };
        let Some(step) = step else { return Ok(None) };
        let mut all = by_id(now)?;
        for Edit { path, before, after } in &step.edits {
            // something of a strip that's gone by now
            let list = LISTS.iter().any(|(list, _)| path[0] == *list);
            let there = || all.get(&path[0]).and_then(|l| l.get(&path[1])).is_some();
            if list && path.len() > 2 && !there() {
                continue;
            }
            put(&mut all, path, if redo { after.clone() } else { before.clone() });
        }
        if redo {
            self.done.push_back(step)
        } else {
            self.undone.push(step)
        }
        let mut config = config(all)?;
        config.prune();
        Ok(Some(config))
    }
}
