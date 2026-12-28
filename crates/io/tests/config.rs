use busmix_io::{Config, Source, bus_index, bus_name};

#[test]
fn examples_are_valid_and_survive_saving() {
    let mut count = 0;
    for file in std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples")).unwrap() {
        let path = file.unwrap().path();
        let config =
            Config::parse(&std::fs::read_to_string(&path).unwrap()).unwrap_or_else(|e| panic!("{path:?}: {e}"));
        assert_eq!(Config::parse(&toml::to_string(&config).unwrap()).unwrap(), config);
        count += 1;
    }
    assert!(count > 0);
}

#[test]
fn mistakes_are_explained() {
    let error = |text: &str| Config::parse(text).unwrap_err();
    assert!(error("[[input]]\nsource = { virtual = 4 }").contains("1 to 3"));
    assert!(error("[[input]]\nsource = { tone = 440.0 }\nto = [\"C1\"]").contains("C1"));
    assert!(error("[[output]]\nbus = \"B1\"\ndevice = \"default\"").contains("microphones"));
    assert!(error("[[microphone]]\nbus = \"b1\"\n[[microphone]]\nbus = \"B1\"").contains("twice"));
    assert!(error("[[input]]\nsource = { tone = 440.0 }\nvolume = 3").contains("volume"));
    assert!(error(&"[[input]]\nsource = { tone = 440.0 }\n".repeat(9)).contains('8'));
    assert!((0..8).all(|b| bus_index(&bus_name(b)) == Ok(b)));
    let config = Config::parse("[[input]]\nsource = { device = \"default\" }\ngain = -6.0").unwrap();
    assert_eq!(config.inputs[0].source, Source::Device("default".into()));
}
