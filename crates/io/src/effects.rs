//! The effects of inputs and buses, as in the configuration file. What isn't given has the engine's usual value.

use crate::plugins::Strip;
use busmix_engine as engine;
use serde::{Deserialize, Serialize};
use std::sync::atomic::Ordering::Relaxed;

macro_rules! settings {
    ($(#[$doc:meta])* $name:ident { $($switch:ident)* ; $($param:ident)* $(; $($(#[$about:meta])* $more:ident: $type:ty)*)? }) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        pub struct $name {
            $(pub $switch: bool,)*
            $(pub $param: f32,)*
            $($($(#[$about])* pub $more: $type,)*)?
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
                Self { $($switch: effect.$switch.load(Relaxed),)* $($param: round(effect.$param.get()),)* $($($more: Default::default(),)*)? }
            }
            pub fn apply(&self, effect: &engine::$name) {
                let normal = Self::default();
                // the usual value may have more digits than the file has
                $(if self.$param == normal.$param { effect.$param.reset() } else { effect.$param.set(self.$param) })*
                $(effect.$switch.store(self.$switch, Relaxed);)*
            }
        }
    };
}

settings! {
    /// See [`engine::NoiseRemoval`].
    NoiseRemoval { on; amount }
}
settings! {
    /// See [`engine::Ducking`].
    Ducking {
        on; threshold range attack hold release;
        /// The IDs of the inputs that turn it down
        #[serde(skip_serializing_if = "Vec::is_empty")]
        listens_to: Vec<String>
        /// Of an input: the IDs of the buses it goes down in, if that's not all of them
        #[serde(skip_serializing_if = "Option::is_none")]
        acts_on: Option<Vec<String>>
    }
}
settings! {
    /// See [`engine::Gate`].
    Gate { on; threshold range hold release }
}
settings! {
    /// See [`engine::Equalizer`].
    Equalizer {
        on cutting cut_steep low_on low_bell low_mid_on mid_on high_on high_bell high_cutting high_cut_steep;
        cut low low_gain low_q low_mid low_mid_gain low_mid_q mid mid_gain mid_q high high_gain high_q high_cut
    }
}
settings! {
    /// See [`engine::Compressor`].
    Compressor { on; threshold ratio attack release makeup }
}
settings! {
    /// See [`engine::Limiter`].
    Limiter { on; ceiling release }
}

/// The effects of a strip that can be used on others: all but ducking, which is about certain strips.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preset {
    #[serde(skip_serializing_if = "is_usual")]
    pub noise: NoiseRemoval,
    /// Only inputs have one. None came from a bus, and then an input's stays as it is.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate: Option<Gate>,
    #[serde(skip_serializing_if = "is_usual")]
    pub equalizer: Equalizer,
    #[serde(skip_serializing_if = "is_usual")]
    pub compressor: Compressor,
    /// The same for buses
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limiter: Option<Limiter>,
}

fn is_usual<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

impl Preset {
    pub fn of(strip: Strip, controls: &engine::Controls) -> Self {
        let effects = strip.effects(controls);
        let input = matches!(strip, Strip::Input(_));
        Self {
            noise: NoiseRemoval::of(&effects.noise),
            gate: input.then(|| Gate::of(&effects.gate)),
            equalizer: Equalizer::of(&effects.equalizer),
            compressor: Compressor::of(&effects.compressor),
            limiter: (!input).then(|| Limiter::of(&effects.limiter)),
        }
    }
    pub(crate) fn apply(&self, strip: Strip, controls: &engine::Controls) {
        let effects = strip.effects(controls);
        self.noise.apply(&effects.noise);
        self.equalizer.apply(&effects.equalizer);
        self.compressor.apply(&effects.compressor);
        match strip {
            Strip::Input(_) => self.gate.iter().for_each(|g| g.apply(&effects.gate)),
            Strip::Bus(_) => self.limiter.iter().for_each(|l| l.apply(&effects.limiter)),
        }
    }
    /// Whether a strip's effects are these, as far as it has them
    pub fn is_on(&self, strip: Strip, controls: &engine::Controls) -> bool {
        let now = Self::of(strip, controls);
        (&now.noise, &now.equalizer, &now.compressor) == (&self.noise, &self.equalizer, &self.compressor)
            && (now.gate.is_none() || self.gate.is_none() || now.gate == self.gate)
            && (now.limiter.is_none() || self.limiter.is_none() || now.limiter == self.limiter)
    }
}
