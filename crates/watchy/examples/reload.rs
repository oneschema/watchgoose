// SPDX-License-Identifier: MPL-2.0

// <llm-prose>
//! Reloads a settings file (a JSON object of strings) whenever it changes, keeping the
//! old settings if the file can't be loaded.
// </llm-prose>

use std::{collections::BTreeMap, env, error::Error, fs, io, path::Path, time::Duration};
use tokio::time::timeout;
use watchy::Watchy;

type Settings = BTreeMap<String, String>;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    let path = env::args_os().nth(1).ok_or("usage: reload SETTINGS_FILE")?;
    let file = Watchy::new().watch_file(path).await?;
    let mut changes = file.subscribe(Duration::from_millis(50));
    let mut settings = Settings::new();
    let mut must_retry = false;
    loop {
        // <llm-prose>
        // The first result arrives immediately, even if the file doesn't exist yet. After
        // a failure we time out instead of waiting only for a change, because the failure
        // can clear up without the file changing.
        // </llm-prose>
        let limit = if must_retry { Duration::from_secs(5) } else { Duration::MAX };
        if let Ok(change) = timeout(limit, changes.next()).await {
            change?;
        }
        // <llm-prose>
        // If the file changes during `load`, another result arrives and we read it again,
        // unless a symlink in the middle of the path is switched and switched back before
        // the next check of the file.
        // </llm-prose>
        let loaded = load(file.path());
        must_retry = loaded.is_err();
        match loaded {
            Ok(Some(new)) => settings = new,
            Ok(None) => println!("there is no settings file"),
            Err(error) => eprintln!("can't load the settings, trying again: {error}"),
        }
        println!("settings: {settings:?}");
    }
}

fn load(path: &Path) -> Result<Option<Settings>, Box<dyn Error>> {
    match fs::read(path) {
        Ok(text) => Ok(Some(serde_json::from_slice(&text)?)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}
