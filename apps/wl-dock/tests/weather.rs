//! The weather plugin on a forecast read from a file (its `file`
//! option, so nothing goes to the network): the label, the card in the
//! popup and on the desktop, the tile, and each kind of sky painting
//! without errors. With `WEATHER_PREVIEW=<dir>`, the cards and tiles are
//! written there as PNGs to look at.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wl_shell_lua::ui::{Kind, Node};
use wl_shell_lua::{
    Axis, Event, InstanceSpec, Reply, RequestKind, Role, Runtime, Settings, Source, Span, Tile,
};
use wl_shell_render::ui;

const WEATHER: &str = include_str!("../../../plugins/weather/init.lua");
const WAIT: Duration = Duration::from_secs(10);

/// An Open-Meteo forecast: `code` now, by day or by night, at `time`
/// (sunrise 08:40, sunset 14:50), and four days ahead.
fn forecast(code: u32, day: bool, time: &str, temp: f64) -> String {
    serde_json::json!({
        "latitude": 59.33,
        "longitude": 18.07,
        "current": {
            "time": format!("2026-12-17T{time}"),
            "temperature_2m": temp,
            "weather_code": code,
            "is_day": if day { 1 } else { 0 },
        },
        "daily": {
            "time": ["2026-12-17", "2026-12-18", "2026-12-19", "2026-12-20", "2026-12-21"],
            "weather_code": [code, 61, 3, 71, 0],
            "temperature_2m_max": [temp + 2.0, 4.2, 3.0, -1.4, -3.0],
            "temperature_2m_min": [temp - 3.0, 0.4, -1.0, -6.5, -9.0],
            "sunrise": ["2026-12-17T08:40", "2026-12-18T08:41", "2026-12-19T08:41", "2026-12-20T08:42", "2026-12-21T08:42"],
            "sunset": ["2026-12-17T14:50", "2026-12-18T14:50", "2026-12-19T14:51", "2026-12-20T14:51", "2026-12-21T14:52"],
        },
    })
    .to_string()
}

/// `forecast` with two days of hours from midnight: it gets colder
/// through the night, rain in the afternoon, and the wind from the
/// southwest growing.
fn with_hours(code: u32, day: bool, time: &str, temp: f64) -> String {
    let mut v: serde_json::Value = serde_json::from_str(&forecast(code, day, time, temp)).unwrap();
    let n = 48;
    let time: Vec<String> = (0..n)
        .map(|i| format!("2026-12-{:02}T{:02}:00", 17 + i / 24, i % 24))
        .collect();
    let f = |g: &dyn Fn(usize) -> f64| (0..n).map(g).collect::<Vec<f64>>();
    v["current"]["apparent_temperature"] = (temp - 4.0).into();
    v["current"]["wind_speed_10m"] = 18.0.into();
    v["current"]["wind_direction_10m"] = 225.0.into();
    v["current"]["wind_gusts_10m"] = 31.0.into();
    v["hourly"] = serde_json::json!({
        "time": time,
        "temperature_2m": f(&|i| temp + 4.0 * ((i as f64 - 14.0) / 24.0 * std::f64::consts::TAU).cos()),
        "weather_code": (0..n).map(|i| if (14..18).contains(&(i % 24)) { 61 } else { 2 }).collect::<Vec<_>>(),
        "is_day": (0..n).map(|i| u8::from((9..15).contains(&(i % 24)))).collect::<Vec<_>>(),
        "precipitation_probability": f(&|i| if (13..19).contains(&(i % 24)) { 70.0 } else { 0.0 }),
        "precipitation": f(&|i| if (14..18).contains(&(i % 24)) { 1.5 } else { 0.0 }),
        "wind_speed_10m": f(&|i| 10.0 + i as f64 / 3.0),
        "wind_direction_10m": f(&|i| 200.0 + i as f64),
        "wind_gusts_10m": f(&|i| 20.0 + i as f64 / 2.0),
    });
    v.to_string()
}

fn spec(id: &str, options: serde_json::Value) -> InstanceSpec {
    InstanceSpec {
        id: id.into(),
        plugin: "weather".into(),
        source: Source::Code {
            name: "weather".into(),
            code: Arc::from(WEATHER),
        },
        role: Role::Widget,
        app: None,
        options,
        budget: 1_000_000,
        shared: false,
    }
}

fn runtime(host: &'static str) -> (Runtime, Receiver<Event>) {
    let (send, recv) = channel();
    let send = Mutex::new(send);
    let settings = Settings {
        host,
        without: if host == "wallpaper" {
            &["span", "banner", "area", "clipboard", "raise", "attention"] as &[&str]
        } else {
            &[]
        },
        ..Settings::default()
    };
    let rt = Runtime::new(settings, move |e| {
        let _ = send.lock().unwrap().send(e);
    })
    .unwrap();
    (rt, recv)
}

fn request(rt: &Runtime, recv: &Receiver<Event>, id: &str, kind: RequestKind) -> Reply {
    let ticket = rt.request(id, kind, WAIT).unwrap();
    let end = Instant::now() + WAIT;
    loop {
        match recv.recv_timeout(end - Instant::now()).expect("no answer") {
            Event::Answer(a) if a.id == ticket.id => return a.result.unwrap(),
            Event::Failed { instance, error } => panic!("{instance}: {error}"),
            _ => {}
        }
    }
}

fn texts(tree: &Node) -> Vec<String> {
    (tree.walk().into_iter())
        .filter_map(|n| match &n.kind {
            Kind::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn label(rt: &Runtime, recv: &Receiver<Event>, id: &str) -> Option<String> {
    match request(rt, recv, id, RequestKind::Label) {
        Reply::Label(l) => l,
        r => panic!("{r:?}"),
    }
}

/// Until `id` has read its forecast: its label.
fn wait_label(rt: &Runtime, recv: &Receiver<Event>, id: &str) -> String {
    let end = Instant::now() + WAIT;
    loop {
        if let Some(l) = label(rt, recv, id).filter(|l| l.contains('°')) {
            return l;
        }
        assert!(Instant::now() < end, "{id}: no forecast");
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct NoImages;

impl ui::Resources for NoImages {
    fn app_icon(&mut self, _: &str, _: u32) -> Option<Arc<wl_shell_render::Image>> {
        None
    }
    fn icon(&mut self, _: &str, _: u32) -> Option<Arc<wl_shell_render::Image>> {
        None
    }
    fn image(&mut self, _: &str) -> Option<Arc<wl_shell_render::Image>> {
        None
    }
}

/// Paint `tree`; the image, premultiplied BGRA.
fn paint(tree: &Arc<Node>, bounds: ui::Bounds, scale: i32) -> wl_shell_render::Image {
    let req = ui::Request::new(tree.clone(), bounds, scale, Arc::new(ui::Theme::default()));
    let mut text = wl_shell_render::text::Text::new();
    ui::render(&req, &mut text, &mut NoImages).image
}

/// Write `img` over a mid grey as `<dir>/<name>.png`, if previews are asked for.
fn preview(img: &wl_shell_render::Image, name: &str) {
    let Some(dir) = std::env::var_os("WEATHER_PREVIEW").map(PathBuf::from) else {
        return;
    };
    std::fs::create_dir_all(&dir).unwrap();
    let mut rgb = Vec::with_capacity((img.width * img.height * 3) as usize);
    for px in img.data.chunks_exact(4) {
        let a = px[3] as u32;
        let over = |c: u8| (c as u32 + 0x80 * (255 - a) / 255).min(255) as u8;
        rgb.extend_from_slice(&[over(px[2]), over(px[1]), over(px[0])]);
    }
    let png = wl_shell_ui::screenshot::png(&rgb, img.width, img.height).unwrap();
    std::fs::write(dir.join(format!("{name}.png")), png).unwrap();
}

fn alpha_at(img: &wl_shell_render::Image, x: u32, y: u32) -> u8 {
    img.data[((y * img.width + x) * 4 + 3) as usize]
}

fn write(dir: &Path, name: &str, text: &str) -> String {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    path.to_string_lossy().into_owned()
}

#[test]
fn skies_cards_and_tiles() {
    let dir = std::env::temp_dir().join(format!("wl-weather-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // Every kind of sky, by day, at night and at sunset.
    let skies = [
        ("clear-day", 0, true, "12:00", 3.4),
        ("clear-night", 1, false, "22:00", -4.6),
        ("clear-dusk", 0, true, "14:30", 1.0),
        ("partly-day", 2, true, "11:00", 5.0),
        ("partly-night", 2, false, "02:00", -1.0),
        ("cloudy-day", 3, true, "12:00", 6.0),
        ("fog-day", 45, true, "10:00", 2.0),
        ("drizzle-day", 53, true, "12:00", 7.0),
        ("rain-day", 63, true, "12:00", 8.0),
        ("rain-night", 65, false, "21:00", 6.0),
        ("sleet-day", 66, true, "12:00", 0.0),
        ("snow-day", 73, true, "12:00", -2.0),
        ("snow-night", 75, false, "23:00", -8.0),
        ("storm-day", 95, true, "13:00", 18.0),
    ];
    let (rt, recv) = runtime("dock");
    let specs = (skies.iter())
        .map(|&(name, code, day, time, temp)| {
            let file = write(
                &dir,
                &format!("{name}.json"),
                &forecast(code, day, time, temp),
            );
            spec(
                name,
                serde_json::json!({ "file": file, "title": "Stockholm", "units": "metric" }),
            )
        })
        .collect();
    rt.configure(specs);

    assert_eq!(wait_label(&rt, &recv, "clear-day"), "3° Clear · Stockholm");
    assert_eq!(
        wait_label(&rt, &recv, "clear-night"),
        "−5° Mostly clear · Stockholm"
    );

    for &(name, ..) in &skies {
        wait_label(&rt, &recv, name);
        let Reply::Popup(Some(tree)) = request(&rt, &recv, name, RequestKind::Popup) else {
            panic!("{name}: no popup");
        };
        let t = texts(&tree);
        assert_eq!(t[0], "Stockholm", "{name}: {t:?}");
        assert_eq!(t.len(), 4 + 4 * 3, "{name}: the four days ahead: {t:?}");
        let img = paint(
            &tree,
            ui::Bounds::Content {
                max_w: 600.0,
                max_h: 600.0,
            },
            2,
        );
        assert_eq!((img.width, img.height), (640, 456), "{name}");
        // The sky fills the card, and its corners are round.
        assert_eq!(alpha_at(&img, 320, 228), 255, "{name}");
        assert_eq!(alpha_at(&img, 4, 228), 255, "{name}");
        assert_eq!(alpha_at(&img, 1, 1), 0, "{name}: a round corner");
        preview(&img, &format!("card-{name}"));

        let tile = Tile {
            w: 96.0,
            h: 96.0,
            span: Span::Normal,
            axis: Axis::Horizontal,
            scale: 2,
            output: None,
        };
        let Reply::Icon(Some(icon)) = request(&rt, &recv, name, RequestKind::Icon(tile)) else {
            panic!("{name}: no icon");
        };
        let img = paint(&icon, ui::Bounds::Exact(96.0, 96.0), 2);
        assert_eq!(alpha_at(&img, 96, 96), 255, "{name}");
        preview(&img, &format!("tile-{name}"));
    }

    // Days ahead: as many as asked, or none.
    let file = write(&dir, "few.json", &forecast(0, true, "12:00", 3.0));
    rt.configure(vec![
        spec(
            "none",
            serde_json::json!({ "file": file, "days": 0, "title": "Home" }),
        ),
        spec("two", serde_json::json!({ "file": file, "days": 2 })),
    ]);
    wait_label(&rt, &recv, "none");
    wait_label(&rt, &recv, "two");
    let Reply::Popup(Some(tree)) = request(&rt, &recv, "none", RequestKind::Popup) else {
        panic!()
    };
    assert_eq!(texts(&tree), ["Home", "3°", "Clear", "H 5°  L 0°"]);
    let Reply::Popup(Some(tree)) = request(&rt, &recv, "two", RequestKind::Popup) else {
        panic!()
    };
    assert_eq!(texts(&tree).len(), 3 + 2 * 3, "no name: {:?}", texts(&tree));

    // On the desktop: the card at its `size`, kept inside the frame.
    let (rt, recv) = runtime("wallpaper");
    let file = write(&dir, "desk.json", &forecast(2, true, "12:00", 5.0));
    rt.configure(vec![spec(
        "desk",
        serde_json::json!({ "file": file, "title": "Stockholm", "size": 400 }),
    )]);
    let frame = |w: f64| wl_shell_lua::Frame {
        w,
        h: 1000.0,
        scale: 1,
        anchor: "top-left".into(),
        scheme: "dark".into(),
        ..Default::default()
    };
    let end = Instant::now() + WAIT;
    let tree = loop {
        if let Reply::Desktop(Some(tree)) =
            request(&rt, &recv, "desk", RequestKind::Desktop(frame(2000.0)))
        {
            break tree;
        }
        assert!(Instant::now() < end, "no card");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(texts(&tree).contains(&"Partly cloudy".to_string()));
    let img = paint(
        &tree,
        ui::Bounds::Content {
            max_w: 2000.0,
            max_h: 1000.0,
        },
        1,
    );
    assert_eq!(img.width, 400);
    preview(&img, "desktop");
    let Reply::Desktop(Some(tree)) =
        request(&rt, &recv, "desk", RequestKind::Desktop(frame(300.0)))
    else {
        panic!()
    };
    let img = paint(
        &tree,
        ui::Bounds::Content {
            max_w: 300.0,
            max_h: 1000.0,
        },
        1,
    );
    assert_eq!(img.width, 300, "narrowed to the frame");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cards_to_swipe_between() {
    let dir = std::env::temp_dir().join(format!("wl-weather-cards-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = write(&dir, "hours.json", &with_hours(2, true, "12:20", 3.0));
    let (rt, recv) = runtime("dock");
    rt.configure(vec![
        spec(
            "all",
            serde_json::json!({ "file": file, "title": "Stockholm", "units": "metric" }),
        ),
        spec(
            "some",
            serde_json::json!({ "file": file, "days": 0, "cards": ["wind", "now"], "wind": "m/s" }),
        ),
        spec("one", serde_json::json!({ "file": file, "cards": ["now"] })),
    ]);
    let popup = |id: &str| {
        wait_label(&rt, &recv, id);
        let Reply::Popup(Some(tree)) = request(&rt, &recv, id, RequestKind::Popup) else {
            panic!("{id}: no popup");
        };
        tree
    };
    // The sky, and over it a page for each card, with dots.
    let tree = popup("all");
    let pages = &tree.children[1];
    assert!(matches!(
        pages.kind,
        Kind::Scroll {
            snap: true,
            horizontal: true
        }
    ));
    assert!(pages.dots.is_some() && pages.handlers.page);
    assert_eq!(pages.children.len(), 4);
    let t = texts(&tree);
    for want in [
        "Next 12 hours",
        "Feels like −1°",
        "Wind",
        "km/h",
        "Now",
        "13",
        "70%",
    ] {
        assert!(t.iter().any(|s| s == want), "{want}: {t:?}");
    }
    for want in ["Gentle breeze", "From the southwest", "Gusts 31 km/h"] {
        assert!(t.iter().any(|s| s == want), "{want}: {t:?}");
    }
    // Each page painted, at its offset.
    let bounds = ui::Bounds::Content {
        max_w: 600.0,
        max_h: 600.0,
    };
    for (i, name) in ["now", "hourly", "temperature", "wind"].iter().enumerate() {
        let mut req = ui::Request::new(tree.clone(), bounds, 2, Arc::new(ui::Theme::default()));
        let key = pages.key.clone().unwrap();
        req.state.scroll = vec![(key, 320.0 * i as f32)];
        let mut text = wl_shell_render::text::Text::new();
        let img = ui::render(&req, &mut text, &mut NoImages).image;
        assert_eq!((img.width, img.height), (640, 484), "{name}");
        preview(&img, &format!("page-{name}"));
    }
    // As asked, in that order; without days ahead, still room for each.
    let tree = popup("some");
    let pages = &tree.children[1];
    assert_eq!(pages.children.len(), 2);
    let t = texts(&pages.children[0]);
    assert!(t.iter().any(|s| s == "m/s"), "{t:?}");
    assert!(t.iter().any(|s| s == "18"), "{t:?}");
    // Short: where from and the gusts on one line.
    assert!(
        t.iter().any(|s| s == "From the southwest, gusts 31 m/s"),
        "{t:?}"
    );
    for (i, name) in ["wind", "now"].iter().enumerate() {
        let mut req = ui::Request::new(tree.clone(), bounds, 2, Arc::new(ui::Theme::default()));
        req.state.scroll = vec![(pages.key.clone().unwrap(), 320.0 * i as f32)];
        let mut text = wl_shell_render::text::Text::new();
        let img = ui::render(&req, &mut text, &mut NoImages).image;
        assert_eq!(img.height, 2 * (156 + 14), "{name}");
        preview(&img, &format!("short-{name}"));
    }
    // One card: no pages.
    let tree = popup("one");
    assert!(matches!(tree.children[1].kind, Kind::Col));
    let _ = std::fs::remove_dir_all(&dir);
}

/// The real thing: a place looked up by name ("Paris, US" picks Texas'
/// over France's), its forecast from Open-Meteo through curl, and the
/// forecast cached for the next start. Needs the network:
/// `cargo test -p wl-dock --test weather -- --ignored`.
#[test]
#[ignore]
fn live_forecast_and_cache() {
    let cache = std::env::temp_dir().join(format!("wl-weather-cache-{}", std::process::id()));
    // The runtime's plugins read the environment of this process.
    unsafe { std::env::set_var("XDG_CACHE_HOME", &cache) };
    let opts = serde_json::json!({ "location": "Paris, US", "units": "imperial" });
    let (rt, recv) = runtime("dock");
    rt.configure(vec![spec("live", opts.clone())]);
    let end = Instant::now() + Duration::from_secs(30);
    let label = loop {
        if let Some(l) = label(&rt, &recv, "live").filter(|l| l.contains('°')) {
            break l;
        }
        assert!(Instant::now() < end, "no forecast");
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(label.ends_with(" · Paris"), "{label}");
    let cached: Vec<_> = std::fs::read_dir(cache.join("wl-shell/weather"))
        .unwrap()
        .collect();
    assert_eq!(cached.len(), 1);
    drop(rt);
    // Started again: the cached forecast at once.
    let (rt, recv) = runtime("dock");
    rt.configure(vec![spec("again", opts)]);
    assert_eq!(wait_label(&rt, &recv, "again"), label);
    let _ = std::fs::remove_dir_all(&cache);
}
