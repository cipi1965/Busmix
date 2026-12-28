use busmix_io::{Config, Source, bus_index, bus_name};

#[test]
fn examples_are_valid_and_survive_saving() {
    for text in [include_str!("../../../examples/call.toml"), include_str!("../../../examples/two-outputs.toml")] {
        let config = Config::parse(text).unwrap();
        assert_eq!(Config::parse(&toml::to_string(&config).unwrap()).unwrap(), config);
    }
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

#[test]
fn strips_keep_their_places() {
    let input = "[[input]]\nsource = { tone = 440.0 }\n";
    let places = |text: &str| Config::parse(text).map(|c| c.strips().map(|(i, _)| i).collect::<Vec<_>>());
    assert_eq!(places(&format!("{input}{input}strip = 5\n{input}")), Ok(vec![0, 4, 5]));
    for wrong in
        ["strip = 0\n".to_owned(), "strip = 9\n".into(), format!("strip = 8\n{input}"), format!("{input}strip = 1\n")]
    {
        assert!(places(&format!("{input}{wrong}")).is_err(), "{wrong}");
    }
}
