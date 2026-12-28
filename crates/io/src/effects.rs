//! The effects of an input, as in the configuration file. What isn't given has the engine's usual value.

use busmix_engine as engine;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering::Relaxed;

macro_rules! settings {
    ($(#[$doc:meta])* $name:ident { $($switch:ident)* ; $($param:ident)* }) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct $name {
            $(pub $switch: bool,)*
            $(pub $param: f32,)*
        }
        impl Default for $name {
            fn default() -> Self {
                Self::of(&engine::$name::default())
            }
        }
        impl $name {
            pub fn of(effect: &engine::$name) -> Self {
                // as shown; exact values would never look tidy
                let round = |value: f32| (value * 10.0).round() / 10.0;
                Self { $($switch: effect.$switch.load(Relaxed),)* $($param: round(effect.$param.get()),)* }
            }
            pub fn apply(&self, effect: &engine::$name) {
                $(effect.$param.set(self.$param);)*
                $(effect.$switch.store(self.$switch, Relaxed);)*
            }
        }
    };
}

settings! {
    /// See [`engine::Gate`].
    Gate { on; threshold range hold release }
}
settings! {
    /// See [`engine::Equalizer`].
    Equalizer { on cutting; cut low low_gain mid mid_gain mid_q high high_gain }
}
settings! {
    /// See [`engine::Compressor`].
    Compressor { on; threshold ratio attack release makeup }
}
