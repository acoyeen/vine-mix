//! Live check for Direct output (ISSUE-063): runs a second, temporary engine
//! in this process with one path, Virtual input -> Listening output, so
//! `share_capture_probe` can be pointed at this process.
//!
//! It uses its own settings file in the temporary folder and never touches
//! the installed application's settings or engine. It does open real
//! devices: the VB-CABLE receive endpoint in shared mode, and the chosen
//! listening device, exclusively when `--direct on`. While that device is
//! held exclusively, nothing else can play to it.
//!
//! ```text
//! direct_output_probe --output-id <endpoint id> --direct on|off [--seconds 20] [--level-db -20]
//! ```

use std::time::{Duration, Instant};

use serde_json::{json, Value};
use vinemix_engine::control::handle;
use vinemix_engine::Engine;
use vinemix_model::config::{edge_json, node_json, DeviceBinding, GraphEdge, GraphNode};

fn option(arguments: &[String], name: &str) -> Option<String> {
    arguments.iter().position(|a| a == name).and_then(|i| arguments.get(i + 1)).cloned()
}

fn main() {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let Some(output_id) = option(&arguments, "--output-id") else {
        eprintln!("usage: direct_output_probe --output-id <endpoint id> --direct on|off [--seconds 20] [--level-db -20]");
        std::process::exit(2);
    };
    let direct = option(&arguments, "--direct").as_deref() == Some("on");
    let seconds: f64 = option(&arguments, "--seconds").and_then(|v| v.parse().ok()).unwrap_or(20.0f64).clamp(3.0, 120.0);
    let level: f64 = option(&arguments, "--level-db").and_then(|v| v.parse().ok()).unwrap_or(-20.0f64).clamp(-60.0, 0.0);

    let directory = std::env::temp_dir().join(format!("vinemix-direct-output-probe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).expect("temporary settings folder");
    let engine = Engine::new(Some(directory.join("settings.json"))).expect("engine");
    engine.start().expect("engine start");

    let endpoints = engine.endpoints();
    let binding = |endpoint: &vinemix_model::status::Endpoint| DeviceBinding {
        id: endpoint.id.clone(),
        stable_id: endpoint.stable_id.clone(),
        name: endpoint.name.clone(),
        channel: -1,
    };
    let cable = endpoints.iter().find(|e| e.direction == "capture" && e.transport == "vbCable" && e.state == "Active");
    let output = endpoints.iter().find(|e| e.direction == "render" && e.id == output_id && e.state == "Active" && e.is_listening());
    let (Some(cable), Some(output)) = (cable, output) else {
        eprintln!("needs an active VB-CABLE receive endpoint and an active listening device with that id");
        std::process::exit(2);
    };
    let mut source = GraphNode::new("probe-in", "virtualInput", "", 0.0, 0.0);
    source.device = binding(cable);
    source.auto_assign_device = false;
    let mut sink = GraphNode::new("probe-out", "output", "", 400.0, 0.0);
    sink.device = binding(output);
    sink.auto_assign_device = false;
    sink.gain_db = level;
    sink.direct = direct;
    let cable_edge = GraphEdge { id: "probe-edge".into(), from: source.id.clone(), to: sink.id.clone(), ..GraphEdge::default() };

    let mut configuration = engine.snapshot()["configuration"].clone();
    let revision = configuration["revision"].as_u64().unwrap_or(0);
    configuration["graph"]["nodes"] = json!([node_json(&source), node_json(&sink)]);
    configuration["graph"]["edges"] = json!([edge_json(&cable_edge)]);
    let reply = handle(&engine, &json!({"protocolVersion": 1, "command": "configure", "configuration": configuration, "expectedRevision": revision}));
    if reply["ok"] != true {
        eprintln!("configuration refused: {reply}");
        std::process::exit(1);
    }
    println!("pid {} direct {} for {seconds:.0} s", std::process::id(), if direct { "on" } else { "off" });

    let started = Instant::now();
    let mut last = String::new();
    while started.elapsed().as_secs_f64() < seconds {
        std::thread::sleep(Duration::from_millis(250));
        let snapshot = engine.snapshot();
        let empty = Vec::new();
        let nodes = snapshot["status"]["nodes"].as_array().unwrap_or(&empty);
        let line: Vec<String> = nodes
            .iter()
            .filter_map(|node: &Value| {
                let id = node["id"].as_str()?;
                let path = &node["path"];
                Some(format!(
                    "{id}: {} [{}] {} Hz x{} underruns {}",
                    path["state"].as_str().unwrap_or("?"),
                    path["message"].as_str().unwrap_or(""),
                    path["rate"],
                    path["channels"],
                    path["underruns"]
                ))
            })
            .collect();
        let line = line.join(" | ");
        if line != last {
            println!("{:>5.1} s  {line}", started.elapsed().as_secs_f64());
            last = line;
        }
    }
    engine.stop();
    drop(engine);
    let _ = std::fs::remove_dir_all(&directory);
    println!("stopped");
}
