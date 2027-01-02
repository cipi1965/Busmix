use busmix_io::{Bus, Config, From, Input, Session, Source, new_id};

fn again(config: &Config) -> Config {
    Config::parse(&toml::to_string(config).unwrap()).unwrap()
}

#[test]
fn examples_are_valid_and_survive_saving() {
    for text in [include_str!("../../../examples/call.toml"), include_str!("../../../examples/two-outputs.toml")] {
        let config = Config::parse(text).unwrap();
        assert_eq!(again(&config), config);
    }
    assert_eq!(again(&Config::default()), Config::default());
}

#[test]
fn mistakes_are_explained() {
    let error = |text: &str| Config::parse(text).unwrap_err();
    let bus = |id: &str, more: &str| format!("[[bus]]\nid = \"{id}\"\nname = \"Bus {id}\"\n{more}\n");
    let input = |id: &str, more: &str| format!("[[input]]\nid = \"{id}\"\nname = \"Input {id}\"\n{more}\n");
    assert!(error(&input("a", "to = [\"nowhere\"]")).contains("nowhere"));
    assert!(error(&(bus("a", "") + &input("a", ""))).contains("twice"));
    assert!(error(&bus("a b", "")).contains("ID"));
    assert!(error("[[bus]]\nid = \"a\"\nname = \" \"").contains("name"));
    assert!(error("[[bus]]\nid = \"a\"\nname = \"tab\\there\"").contains("name"));
    assert!(error(&bus("a", "volume = 3")).contains("volume"));
    assert!(error(&bus("a", "device = \"default\"\nmicrophone = true")).contains("microphone"));
    assert!(error(&input("a", "source = [{ from = \"output\" }, { from = \"output\" }]")).contains("twice"));
    assert!(error(&input("a", "source = [{ from = \"sendspin\" }, { from = \"sendspin\" }]")).contains("twice"));
    assert!(error(&input("a", "source = [{ from = { tone = 0.1 } }]")).contains("0.1 Hz"));
    assert!(error(&(0..65).map(|n| bus(&n.to_string(), "")).collect::<String>()).contains("64"));
    // buses can go to buses, but not round in a circle
    let line = bus("a", "to = [\"b\", \"c\"]") + &bus("b", "to = [\"c\"]");
    assert!(Config::parse(&(line.clone() + &bus("c", ""))).is_ok());
    assert!(error(&(line + &bus("c", "to = [\"a\"]"))).contains("comes back"));
    assert!(error(&bus("a", "to = [\"a\"]")).contains("comes back"));
}

#[test]
fn the_system_can_be_kept_at_an_output() {
    let strips = "[[input]]\nid = \"a\"\nname = \"A\"\nsource = [{ from = \"output\" }]\n\
                  [[input]]\nid = \"b\"\nname = \"B\"\n[[bus]]\nid = \"c\"\nname = \"C\"\n";
    let sound = |line: &str| Config::parse(&format!("[sound]\n{line}\n{strips}"));
    let config = sound("output = \"a\"\nvolume_buttons = \"c\"").unwrap();
    assert_eq!((config.output.as_deref(), config.volume_buttons.as_deref()), (Some("a"), Some("c")));
    assert_eq!(again(&config), config);
    assert!(sound("output = \"b\"").unwrap_err().contains("output can't be b"));
    assert!(sound("volume_buttons = \"a\"").unwrap_err().contains("can't control a"));

    let session = Session::start(&config, None).unwrap();
    assert_eq!(session.config(), config);
    let layout = session.layout();
    assert!(session.keep_output(Some(layout.inputs[1].index)).is_err());
    session.remove_bus(layout.buses[0].index);
    session.remove_input(layout.inputs[0].index);
    let now = session.config();
    assert_eq!((now.output, now.volume_buttons), (None, None));
    session.apply(&config, 0.0).unwrap();
    assert_eq!(session.config(), config);
}

#[test]
fn effects_are_saved_if_they_were_changed() {
    let text = "[[input]]\nid = \"a\"\nname = \"Voice\"\n[input.gate]\non = true\n[input.equalizer]\nmid_gain = -3.5";
    let config = Config::parse(text).unwrap();
    let voice = &config.inputs[0];
    assert_eq!((voice.gate.on, voice.gate.threshold, voice.gate.range), (true, -45.0, 40.0));
    assert_eq!((voice.equalizer.on, voice.equalizer.mid_gain, voice.equalizer.cut), (false, -3.5, 80.0));
    assert_eq!(again(&config), config);
    let saved = toml::to_string(&config).unwrap();
    assert!(saved.contains("[input.gate]") && !saved.contains("compressor"), "{saved}");
    // from before there were six bands, it sounds the same: the others do nothing, and the shelves are as they were
    let equalizer = busmix_io::engine::Equalizer::default();
    voice.equalizer.apply(&equalizer);
    let before = busmix_io::engine::Equalizer::default();
    before.mid_gain.set(-3.5);
    [&equalizer, &before].iter().for_each(|e| e.low_gain.set(6.0));
    for hz in [30.0, 150.0, 400.0, 2500.0, 16_000.0, 20_000.0] {
        assert_eq!(equalizer.response(hz, 48_000.0), before.response(hz, 48_000.0));
    }
    assert!(Config::parse(&text.replace("mid_gain", "loud")).unwrap_err().contains("loud"));
}

#[test]
fn routes_have_levels() {
    let text = "[[input]]\nid = \"a\"\nname = \"A\"\nto = [\"x\"]\nlevels = { x = -6.5, y = -20.0 }\n\
        [[bus]]\nid = \"x\"\nname = \"X\"\nto = [\"y\"]\nlevels = { y = -3.0 }\n[[bus]]\nid = \"y\"\nname = \"Y\"";
    let config = Config::parse(text).unwrap();
    assert_eq!((config.inputs[0].levels["x"], config.buses[0].levels["y"]), (-6.5, -3.0));
    assert_eq!(again(&config), config);
    for wrong in [text.replace("y = -20", "z = -20"), text.replace("y = -3", "z = -3")] {
        assert!(Config::parse(&wrong).unwrap_err().contains("ID z"));
    }
}

#[test]
fn ids_are_new_each_time() {
    let ids: std::collections::HashSet<_> = (0..1000).map(|_| new_id()).collect();
    assert_eq!(ids.len(), 1000);
    let bus = |id| Bus { microphone: true, ..Bus::new(id, "x".into()) };
    let config = Config { buses: ids.into_iter().take(64).map(bus).collect(), ..Default::default() };
    assert_eq!(config.check(), Ok(()));
}

#[test]
fn old_files_still_work() {
    let old = Config::parse(include_str!("old/call.toml")).unwrap();
    // applications know the devices by these, so they must stay
    let buses: Vec<_> = old.buses.iter().map(|b| (b.id.as_str(), b.name.as_str(), b.microphone)).collect();
    assert_eq!(buses, [("a1", "A1", false), ("b1", "Busmix B1", true)]);
    assert_eq!(old.buses[0].device.as_deref(), Some("default"));
    let last = Input {
        number: 3,
        to: vec!["a1".into()],
        sources: vec![Source::new(From::Output)],
        ..Input::new("in1".into(), "Busmix In 1".into())
    };
    assert_eq!((old.inputs.len(), &old.inputs[2]), (3, &last));
    assert_eq!((old.inputs[1].gain, &old.inputs[1].to), (-10.0, &vec!["a1".to_owned(), "b1".into()]));
    assert_eq!(again(&old), old);

    let two = Config::parse(include_str!("old/two-outputs.toml")).unwrap();
    assert_eq!(two.buses.iter().map(|b| b.gain).collect::<Vec<_>>(), [0.0, -6.0]);
    // places only set the order now, and what went nowhere is left out
    let text = "[[input]]\nstrip = 5\nsource = { tone = 440.0 }\nto = [\"A3\", \"B2\"]\n\
                [[input]]\nstrip = 2\nsource = { app = \"no.such.app\" }\nunmuted = true\n[[microphone]]\nbus = \"b2\"";
    let config = Config::parse(text).unwrap();
    assert_eq!(config.inputs[1].sources[0].from, From::Tone(440.0));
    assert_eq!(config.inputs[1].to, ["b2"]);
    assert!(config.inputs[0].sources[0].direct);
    assert!(Config::parse("[[input]]\nsource = { tone = 440.0 }\nvolume = 3").unwrap_err().contains("volume"));
}

#[test]
fn sound_settings_are_optional_and_checked() {
    let of = |text: &str| Config::parse(text).map(|c| c.sound);
    assert_eq!(of(""), Ok(busmix_io::Sound { rate: 48_000, buffer: 480 }));
    assert_eq!(of("[sound]\nrate = 96000"), Ok(busmix_io::Sound { rate: 96_000, buffer: 480 }));
    assert!(of("[sound]\nrate = 12345").unwrap_err().contains("44100"));
    assert!(of("[sound]\nbuffer = 5").is_err() && of("[sound]\nbufer = 5").is_err());
    assert_eq!(toml::to_string(&Config::default()).unwrap(), "");
}

#[test]
fn strips_can_be_sendspin_devices() {
    let text = "[[input]]\nid = \"a\"\nname = \"A\"\nsource = [{ from = \"sendspin\", gain = -3.0 }]\n\
                [[bus]]\nid = \"b\"\nname = \"B\"\ndevice = \"x\"\nsendspin = true";
    let config = Config::parse(text).unwrap();
    assert_eq!((&config.inputs[0].sources[0].from, config.buses[0].sendspin), (&From::Sendspin, true));
    assert_eq!(again(&config), config);
    // the secrets aren't in it
    assert!(!toml::to_string(&config).unwrap().contains("private"));
}

#[test]
fn the_main_output_is_a_physical_bus() {
    let with = |main: &str| {
        let buses = "[[bus]]\nid = \"a\"\nname = \"A\"\n[[bus]]\nid = \"b\"\nname = \"B\"\ndevice = \"x\"\n";
        Config::parse(&format!("[sound]\nmain = \"{main}\"\n{buses}"))
    };
    let config = with("b").unwrap();
    assert_eq!(config.main.as_deref(), Some("b"));
    assert_eq!(again(&config), config);
    assert!(with("a").is_err());
    assert!(with("c").unwrap_err().contains("main output"));
}

#[test]
fn devices_can_have_their_own_buffers() {
    let text = "[sound.devices]\n\"AppleHDA:1,0\" = 64\n\"Head phones\" = 1024\n";
    let config = Config::parse(text).unwrap();
    assert_eq!(config.sound, busmix_io::Sound::default());
    assert_eq!(config.buffers, [("AppleHDA:1,0".to_owned(), 64), ("Head phones".to_owned(), 1024)].into());
    assert_eq!(again(&config), config);
    assert!(Config::parse("[sound.devices]\nx = 5").unwrap_err().contains("32"));
}

#[test]
fn strips_get_numbers() {
    let text = r#"
        input = [{ id = "a", name = "A" }, { id = "b", name = "B", number = 1 }, { id = "c", name = "C", number = 1 }]
        bus = [
            { id = "d", name = "D", device = "default" }, { id = "e", name = "E" },
            { id = "f", name = "F", number = 4 }, { id = "g", name = "G", device = "other" }
        ]
    "#;
    let config = Config::parse(text).unwrap();
    // those that have one keep it, and each kind of bus has its own
    assert_eq!(config.inputs.iter().map(|i| i.number).collect::<Vec<_>>(), [2, 1, 3]);
    assert_eq!(config.buses.iter().map(|b| b.number).collect::<Vec<_>>(), [1, 1, 4, 2]);
    assert_eq!(Config::parse(&toml::to_string(&config).unwrap()), Ok(config));
}

#[test]
fn channels_and_grids_are_checked() {
    let text = |input: &str, bus: &str| {
        format!(
            "[[input]]\nid = \"a\"\nname = \"A\"\n{input}\n[[bus]]\nid = \"b\"\nname = \"B\"\ndevice = \"d\"\n{bus}\n"
        )
    };
    let source = |channels: &str| format!("source = [{{ from = {{ device = \"d\" }}, channels = {channels} }}]");
    let good = [
        ("channels = 8\nto = [\"b\"]\ngrids = { b = [[8, 1, -12.5], [1, 2, 0.0]] }", "outputs = [3, 4]"),
        ("channels = 4\ngrids = { b = [] }", "channels = 6\noutputs = [1]"),
        ("", "channels = 4\nmatrix = [[1, 1, 0.0], [4, 64, -12.5]]"),
        ("", "matrix = []"),
        ("channels = 6\nmixes = { b = { to = \"adaptive\" } }", ""),
        ("", "channels = 6\nadaptive = true"),
        ("mixes = { b = { to = \"surround\", centre = 30 } }\ngrids = { b = [[6, 6, 0.0]] }", "channels = 6"),
        ("mixes = { b = { to = \"everywhere\" } }", "channels = 8"),
        (&source("[64]"), "channels = 2"),
    ];
    for (input, bus) in good {
        let config = Config::parse(&text(input, bus)).unwrap();
        assert_eq!(Config::parse(&toml::to_string(&config).unwrap()).unwrap(), config);
    }
    let bad = [
        ("channels = 3", ""),
        ("channels = 10", ""),
        ("", "channels = 0"),
        ("", "outputs = [1, 2, 3]"),
        ("", "outputs = [0]"),
        ("", "outputs = [2, 2]"),
        ("", "matrix = [[3, 1, 0.0]]"),
        ("", "matrix = [[1, 65, 0.0]]"),
        ("", "matrix = [[0, 1, 0.0]]"),
        ("", "matrix = [[1, 1, 0.5]]"),
        (&source("[65]"), ""),
        (&source("[1, 2, 3, 4]"), ""),
        ("grids = { b = [[3, 1, 0.0]] }", ""),
        ("channels = 4\ngrids = { b = [[3, 3, 0.0]] }", ""),
        ("grids = { b = [[0, 1, 0.0]] }", ""),
        ("grids = { b = [[1, 1, 3.0]] }", ""),
        ("grids = { b = [[1, 1, nan]] }", ""),
        ("grids = { x = [[1, 1, 0.0]] }", ""),
        ("mixes = { x = { to = \"surround\" } }", ""),
        ("mixes = { b = { to = \"surround\" } }", "channels = 4"),
        ("mixes = { b = { to = \"adaptive\" } }", "channels = 6"),
        ("mixes = { b = { to = \"surround\", centre = 101 } }", "channels = 6"),
        ("mixes = { b = { to = \"surround\" } }\ngrids = { b = [[1, 2, 0.0]] }", "channels = 6"),
        ("mixes = { b = { to = \"surround\" } }\ngrids = { b = [[7, 7, 0.0]] }", "channels = 6"),
    ];
    for (input, bus) in bad {
        assert!(Config::parse(&text(input, bus)).is_err(), "{input} {bus}");
    }
    // setups from before have two channels everywhere, and are saved without a word about it
    let plain = Config::parse(&text("", "")).unwrap();
    assert_eq!((plain.inputs[0].channels, plain.buses[0].channels), (2, 2));
    let saved = toml::to_string(&plain).unwrap();
    assert!(!["channels", "matrix", "mixes", "adaptive"].iter().any(|new| saved.contains(new)));
    let ours = text("", "matrix = []").replace("\ndevice = \"d\"\n", "\n");
    assert!(Config::parse(&ours).is_err(), "one without a device has no outputs: {ours}");
}

#[test]
fn inserts_are_kept() {
    let text = |id: &str, insert: &str| {
        format!("[[input]]\nid = \"{id}\"\nname = \"A\"\n{insert}\n[[bus]]\nid = \"a-send\"\nname = \"B\"\n{insert}\n")
    };
    let long = "x".repeat(60);
    for insert in [
        "insert = { daw = true, on = false }",
        "insert = { output = \"d\", outputs = [3, 4], input = \"default\", inputs = [1], silent = true }",
        "insert = { input = \"d\", send = -6.0, return = 3.5 }",
    ] {
        let config = Config::parse(&text("i", insert)).unwrap();
        assert_ne!(config.inputs[0].detour, Default::default());
        assert_eq!(config.inputs[0].detour, config.buses[0].detour);
        assert_eq!(Config::parse(&toml::to_string(&config).unwrap()).unwrap(), config);
        // the session gives back what it got
        assert_eq!(busmix_io::Session::start(&config, None).unwrap().config(), config);
    }
    let bad = [
        ("i", "insert = { outputs = [1, 2, 3] }"),
        ("i", "insert = { inputs = [0] }"),
        ("i", "insert = { what = 1 }"),
        // its devices need IDs that nothing else has
        ("a", "insert = { daw = true }"),
        (&long, "insert = { daw = true }"),
    ];
    for (id, insert) in bad {
        assert!(Config::parse(&text(id, insert)).is_err(), "{id} {insert}");
    }
    let plain = toml::to_string(&Config::parse(&text("i", "")).unwrap()).unwrap();
    assert!(!plain.contains("insert"), "{plain}");
}

#[test]
fn faders_have_a_maximum() {
    let text = "[faders]\nmost = 24.0\n[[input]]\nid = \"a\"\nname = \"A\"\ngain = 20.0\n";
    let config = Config::parse(text).unwrap();
    assert_eq!((config.faders.most, again(&config)), (24.0, config.clone()));
    // before the levels are set, or they'd be cut
    let session = busmix_io::Session::start(&config, None).unwrap();
    let kept = session.config();
    assert_eq!((kept.faders, kept.inputs[0].gain), (config.faders, 20.0));
    // the usual one isn't written
    let usual = toml::to_string(&Config::parse(&text.replace("24", "12")).unwrap()).unwrap();
    assert!(!usual.contains("faders"), "{usual}");
    for bad in ["5.0", "36.5", "nan"] {
        assert!(Config::parse(&text.replace("24.0", bad)).is_err(), "{bad}");
    }
}

#[test]
fn vban_streams_come_in_and_go_out() {
    let text = "[vban]\nport = 7000\n\
                [[input]]\nid = \"a\"\nname = \"A\"\n\
                source = [{ from = { vban = { name = \"Stream1\", address = \"192.168.1.20\" } }, delay = 50 }]\n\
                [[bus]]\nid = \"b\"\nname = \"B\"\n\
                vban = { on = true, to = [{ address = \"192.168.1.31\", name = \"Speakers\", bits = 24 }] }";
    let config = Config::parse(text).unwrap();
    let source = &config.inputs[0].sources[0];
    let From::Vban(stream) = &source.from else { panic!("{source:?}") };
    assert_eq!((stream.name.as_str(), stream.address.to_string().as_str()), ("Stream1", "192.168.1.20"));
    assert_eq!((source.delay, config.vban_port.port), (50, 7000));
    let place = &config.buses[0].vban.places[0];
    assert_eq!((place.port, place.bits, config.buses[0].vban.sends()), (6980, 24, true));
    assert_eq!(again(&config), config);
    // the usual delay and port aren't written
    let usual = text.replace("port = 7000", "").replace(", delay = 50", "");
    let usual = toml::to_string(&Config::parse(&usual).unwrap()).unwrap();
    assert!(!usual.contains("delay") && !usual.contains("port"), "{usual}");

    for (good, bad) in [
        ("port = 7000", "port = 80"),
        ("delay = 50", "delay = 4000"),
        ("192.168.1.20", "studio"),
        ("192.168.1.31", "0.0.0.0"),
        ("Stream1", "a name that is too long"),
        ("Speakers", "K\u{fc}che"),
        ("bits = 24", "bits = 20"),
    ] {
        assert!(Config::parse(&text.replace(good, bad)).is_err(), "{bad}");
    }
}

#[test]
fn delays_and_loudness_targets_are_kept_and_checked() {
    let setup = |more: &str| format!("[[bus]]\nid = \"a\"\nname = \"A\"\nchannels = 4\n{more}");
    let plain = Config::parse(&setup("")).unwrap();
    assert!(!toml::to_string(&plain).unwrap().contains("delay"));
    let text = "delay = { on = true, all = 40.0, channels = [0.0, 0.0, 35.0] }\nloudness_target = -23.0";
    let config = Config::parse(&setup(text)).unwrap();
    assert_eq!((config.buses[0].delay.channels[2], config.buses[0].loudness_target), (35.0, Some(-23.0)));
    assert_eq!(again(&config), config);
    for (wrong, why) in [
        ("delay = { all = 1000.1 }", "0 to 1000 ms"),
        ("delay = { all = -1.0 }", "0 to 1000 ms"),
        ("delay = { channels = [101.0] }", "0 to 100 ms"),
        ("delay = { channels = [0.0, 0.0, 0.0, 0.0, 1.0] }", "5 delays for 4 channels"),
        ("loudness_target = 3.0", "can't be a target"),
        ("loudness_target = nan", "can't be a target"),
    ] {
        let error = Config::parse(&setup(wrong)).unwrap_err();
        assert!(error.contains(why), "{wrong}: {error}");
    }
}
