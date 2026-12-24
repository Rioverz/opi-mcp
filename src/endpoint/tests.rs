use super::*;

fn environment(pairs: &[(&str, &str)]) -> BTreeMap<String, OsString> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
        .collect()
}

#[test]
fn the_flag_wins_over_the_variable() {
    let environment = user_environment(&[(HUB_URL_VARIABLE, "wss://127.0.0.1:2")]);
    let chosen = Endpoint::choose(Some("wss://127.0.0.1:1".to_owned()), &environment);
    assert_eq!(chosen, Ok(run_folder_dial()));
}

#[test]
fn the_variable_wins_over_discovery_and_an_empty_one_counts_as_unset() {
    let dir = std::env::temp_dir();
    let data = dir.to_str().unwrap();
    let chosen = Endpoint::choose(
        None,
        &environment(&[
            (HUB_URL_VARIABLE, "wss://127.0.0.1:2"),
            (DATA_DIR_VARIABLE, data),
        ]),
    );
    assert_eq!(
        chosen,
        Ok(Endpoint::Url {
            url: "wss://127.0.0.1:2".to_owned(),
            run_dir: std::path::absolute(&dir).unwrap(),
        })
    );
    let chosen = Endpoint::choose(
        None,
        &environment(&[(HUB_URL_VARIABLE, ""), (DATA_DIR_VARIABLE, data)]),
    );
    assert_eq!(
        chosen,
        Ok(Endpoint::Discovered(std::path::absolute(&dir).unwrap()))
    );
}

#[test]
fn a_variable_of_spaces_counts_as_unset() {
    let dir = std::env::temp_dir();
    let chosen = Endpoint::choose(
        None,
        &environment(&[
            (HUB_URL_VARIABLE, "   "),
            (DATA_DIR_VARIABLE, dir.to_str().unwrap()),
        ]),
    );
    assert_eq!(
        chosen,
        Ok(Endpoint::Discovered(std::path::absolute(&dir).unwrap()))
    );
}

// Pin store folder that choose gives for this environment
fn state_dir_of(environment: &BTreeMap<String, OsString>) -> PathBuf {
    absolute(HubPaths::default_state_dir(environment, HostOs::current()).unwrap())
}

/// Data folder of `user_environment`
const DATA_DIR: &str = "/data/hub";
/// Key file the key file tests name
const KEY_FILE: &str = "/keys/access.key";

// Run folder dial to port 1 with the data folder of user_environment
fn run_folder_dial() -> Endpoint {
    Endpoint::Url {
        url: "wss://127.0.0.1:1".to_owned(),
        run_dir: std::path::absolute(DATA_DIR).unwrap(),
    }
}

// User folders as all three systems read them, with a data folder
fn user_environment(pairs: &[(&str, &str)]) -> BTreeMap<String, OsString> {
    let mut values = environment(&[
        ("HOME", "/home/user"),
        ("XDG_STATE_HOME", "/home/user/.local/state"),
        ("LOCALAPPDATA", "C:/Users/user/AppData/Local"),
        (DATA_DIR_VARIABLE, DATA_DIR),
    ]);
    values.extend(environment(pairs));
    values
}

#[test]
fn a_key_file_and_a_flag_choose_the_key_file_dial() {
    let environment = user_environment(&[(KEY_FILE_VARIABLE, KEY_FILE)]);
    let chosen = Endpoint::choose(Some("wss://127.0.0.1:1".to_owned()), &environment);
    let state_dir = state_dir_of(&environment);
    // The pin store ignores the data folder, the run folder does not
    assert!(!state_dir.starts_with(DATA_DIR), "{state_dir:?}");
    assert_eq!(
        chosen,
        Ok(Endpoint::KeyFile {
            url: "wss://127.0.0.1:1".to_owned(),
            key_file: PathBuf::from(KEY_FILE),
            state_dir,
        })
    );
}

#[test]
fn a_key_file_and_the_url_variable_choose_the_key_file_dial() {
    let environment = user_environment(&[
        (KEY_FILE_VARIABLE, KEY_FILE),
        (HUB_URL_VARIABLE, "wss://127.0.0.1:2"),
    ]);
    assert_eq!(
        Endpoint::choose(None, &environment),
        Ok(Endpoint::KeyFile {
            url: "wss://127.0.0.1:2".to_owned(),
            key_file: PathBuf::from(KEY_FILE),
            state_dir: state_dir_of(&environment),
        })
    );
}

#[test]
fn a_url_without_a_key_file_chooses_the_run_folder_dial() {
    let environment = user_environment(&[]);
    let url = run_folder_dial();
    assert_eq!(
        Endpoint::choose(Some("wss://127.0.0.1:1".to_owned()), &environment),
        Ok(url.clone())
    );
    let environment = user_environment(&[(HUB_URL_VARIABLE, "wss://127.0.0.1:1")]);
    assert_eq!(Endpoint::choose(None, &environment), Ok(url));
}

#[test]
fn a_discovered_endpoint_names_the_discovery_file_and_not_opi_hub() {
    let dir = std::path::absolute(DATA_DIR).unwrap();
    let shown = Endpoint::Discovered(dir.clone()).to_string();
    assert_eq!(
        shown,
        format!(
            "the address in {}",
            opi_protocol::discovery_path_in(&dir).display()
        )
    );
    assert!(!shown.contains("opi-hub"), "{shown}");
}

#[test]
fn nothing_set_chooses_discovery() {
    assert_eq!(
        Endpoint::choose(None, &user_environment(&[])),
        Ok(Endpoint::Discovered(std::path::absolute(DATA_DIR).unwrap()))
    );
}

#[test]
fn a_blank_key_file_counts_as_unset() {
    let environment = user_environment(&[(KEY_FILE_VARIABLE, "")]);
    assert_eq!(
        Endpoint::choose(Some("wss://127.0.0.1:1".to_owned()), &environment),
        Ok(run_folder_dial())
    );
}

#[test]
fn a_key_file_without_a_url_is_a_usage_error() {
    let environment = user_environment(&[(KEY_FILE_VARIABLE, KEY_FILE)]);
    let chosen = Endpoint::choose(None, &environment);
    assert_eq!(chosen, Err(ChooseError::Usage(KEY_FILE_NEEDS_URL)));
    let text = chosen.unwrap_err().to_string();
    for named in [KEY_FILE_VARIABLE, "--hub", HUB_URL_VARIABLE] {
        assert!(text.contains(named), "{named} not in {text:?}");
    }
}

#[test]
fn a_key_file_endpoint_names_its_key_file() {
    let endpoint = Endpoint::KeyFile {
        url: "wss://127.0.0.1:1".to_owned(),
        key_file: PathBuf::from(KEY_FILE),
        state_dir: PathBuf::from("/state"),
    };
    let text = endpoint.to_string();
    assert!(text.starts_with("wss://127.0.0.1:1"), "{text}");
    assert!(text.contains(KEY_FILE), "{text}");
}
