//! The urgency plugin finding its adapter by module name along the search
//! path: one of yours (`<name>`), and one of its own (`urgency.<name>`)
//! that a file of yours earlier on the path replaces.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use wl_shell_lua::{Event, InstanceSpec, Role, Runtime, Settings, Source};

const WAIT: Duration = Duration::from_secs(10);

/// An adapter whose stream says window 1 of `app` is urgent, then waits.
fn adapter(app: &str) -> String {
    format!(
        "return {{
           command = {{ 'sh', '-c', 'echo go; sleep 30' }},
           line = function(line, s) s:window('1', {{ app = '{app}', urgent = true }}) end,
         }}"
    )
}

/// The checkout's plugins, as packages install them.
fn installed() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins")
}

/// The urgency plugin with `adapter = name`, along `dirs`.
fn start(dirs: Vec<PathBuf>, name: &str) -> (Runtime, Receiver<Event>) {
    let (send, recv) = channel();
    let send = Mutex::new(send);
    let settings = Settings {
        dirs: dirs.clone(),
        ..Settings::default()
    };
    let rt = Runtime::new(settings, move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    rt.configure(vec![InstanceSpec {
        id: "plugin:urgency".into(),
        plugin: "urgency".into(),
        source: Source::File(wl_shell_lua::modules::find(&dirs, "urgency").unwrap()),
        role: Role::Plugin,
        app: None,
        options: serde_json::json!({ "adapter": name }),
        budget: 1_000_000,
        shared: false,
    }]);
    (rt, recv)
}

/// The apps the first attention lights.
fn lit(recv: &Receiver<Event>) -> Vec<String> {
    let end = Instant::now() + WAIT;
    loop {
        match recv.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok(Event::Attention {
                attention: Some(a), ..
            }) => return a.apps,
            Ok(Event::Failed { error, .. }) => panic!("failed: {error}"),
            Ok(_) => continue,
            Err(_) => panic!("no attention"),
        }
    }
}

#[test]
fn adapters_are_module_names() {
    let mine = std::env::temp_dir().join(format!("wl-dock-urgency-{}", std::process::id()));
    std::fs::create_dir_all(mine.join("urgency")).unwrap();
    std::fs::write(mine.join("mycomp.lua"), adapter("foot")).unwrap();

    // Yours, by its name: `mycomp.lua` on the search path.
    let (rt, recv) = start(vec![mine.clone(), installed()], "mycomp");
    assert_eq!(lit(&recv), ["foot"]);
    drop(rt);

    // One of its own is `urgency.<name>`; a file earlier on the path
    // replaces it.
    assert!(installed().join("urgency/niri.lua").is_file());
    std::fs::write(mine.join("urgency/niri.lua"), adapter("mine")).unwrap();
    let (rt, recv) = start(vec![mine.clone(), installed()], "niri");
    assert_eq!(lit(&recv), ["mine"]);
    drop(rt);

    std::fs::remove_dir_all(&mine).unwrap();
}

