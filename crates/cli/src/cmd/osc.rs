//! `avatar osc` — drive or observe a running VRChat avatar over OSC, and the analog-gesture daemon.

use std::net::{SocketAddr, ToSocketAddrs as _};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use avatar_osc::{
    AvatarConfig, AvatarParam, InputAxis, InputButton, OscValue, ParamClient, ParamValue, discover,
};
use clap::{Args, Subcommand};

use crate::cmd::{parse_bool, parse_bool_opt};

#[derive(Subcommand, Debug)]
pub enum OscCommand {
    /// Set one avatar parameter: `/avatar/parameters/<NAME>`.
    Send(OscSendArgs),
    /// Send an input axis (`-1..1`) or button (`true`/`false`): `/input/<NAME>`.
    Input(OscInputArgs),
    /// Listen for the avatar parameters VRChat broadcasts and print each update.
    Monitor(OscMonitorArgs),
    /// Record the parameter stream and reduce it to a report: per-parameter counts/values, plus
    /// the gesture cross-tab (which `GestureLeft`/`GestureRight` values arrived, and the weight
    /// range each covered while held) — the ground truth for "what does my controller deliver?".
    Capture(OscCaptureArgs),
    /// Request VRChat switch avatars: `/avatar/change <blueprint-id>`.
    Change(OscChangeArgs),
    /// Parse an avatar's OSC config JSON and list its parameters (offline; no socket).
    Query(OscQueryArgs),
    /// Find running OSCQuery services over mDNS, and show a VRChat client's live parameters.
    Discover(OscDiscoverArgs),
    /// Run the analog-gesture daemon: map a controller trigger → `Gesture*`/`Gesture*Weight` over
    /// OSC. With no on-device input backend headless, this drives a synthetic demo trigger sweep.
    Gestures(OscGesturesArgs),
    /// Replay a captured parameter log (`osc capture -o …`) through a `.controller`'s state
    /// machines offline: the state timeline + dwell/blend summary the avatar's FX actually went
    /// through — capture proves what VRChat delivered, replay proves what the controller did.
    Replay(crate::cmd::replay::OscReplayArgs),
}

/// Where a running VRChat listens for our messages (its default OSC-in port is 9000).
#[derive(Args, Debug)]
pub struct OscTarget {
    /// Host VRChat is reachable at.
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    /// Port VRChat listens on for incoming OSC.
    #[arg(long, default_value_t = avatar_osc::VRCHAT_RECV_PORT)]
    port: u16,
}

#[derive(Args, Debug)]
pub struct OscSendArgs {
    /// Parameter name (without the `/avatar/parameters/` prefix).
    name: String,
    /// Value: an integer (int), `true`/`false` (bool), or anything else parses as float.
    /// Override the auto-detected type with `--type`, e.g. `1 --type bool`.
    #[arg(allow_hyphen_values = true)]
    value: String,
    /// Force the OSC value type instead of auto-detecting from `value`.
    #[arg(long = "type", value_enum)]
    value_type: Option<OscValueType>,
    #[command(flatten)]
    target: OscTarget,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum OscValueType {
    Bool,
    Int,
    Float,
}

#[derive(Args, Debug)]
pub struct OscInputArgs {
    /// Input name — a VRChat axis (e.g. `Vertical`) or button (e.g. `Jump`).
    name: String,
    /// Axis value (`-1..1`) or button state (`true`/`false`), matching the input's kind.
    #[arg(allow_hyphen_values = true)]
    value: String,
    #[command(flatten)]
    target: OscTarget,
}

#[derive(Args, Debug)]
pub struct OscChangeArgs {
    /// Avatar blueprint id (`avtr_…`).
    id: String,
    #[command(flatten)]
    target: OscTarget,
}

#[derive(Args, Debug)]
pub struct OscCaptureArgs {
    /// Address to listen on (VRChat's default OSC-out port is 9001).
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    /// Port to listen on for VRChat's outgoing parameters.
    #[arg(long, default_value_t = avatar_osc::VRCHAT_SEND_PORT)]
    port: u16,
    /// Capture length. The summary prints when it elapses.
    #[arg(long, default_value_t = 60)]
    seconds: u64,
    /// Also append every raw event as JSON lines here (written as it arrives, so a cut-short
    /// session still keeps its data). An existing log is continued, timestamps included.
    #[arg(short, long)]
    output: Option<std::path::PathBuf>,
    /// Don't echo each update live (the summary still prints).
    #[arg(long)]
    quiet: bool,
    /// Print the summary as JSON instead of the table.
    #[arg(long)]
    json: bool,
    /// Don't advertise an OSCQuery service over mDNS. Without advertisement only legacy
    /// fixed-port output (9001) is captured; modern VRChat routes output to discovered services.
    #[arg(long)]
    no_advertise: bool,
}

pub fn capture(args: &OscCaptureArgs) -> Result<()> {
    // Bind the requested port; if it's taken (another OSC app), fall back to an ephemeral port —
    // with OSCQuery advertisement the actual number no longer matters.
    let target = ("127.0.0.1", avatar_osc::VRCHAT_RECV_PORT);
    let mut client = match ParamClient::new((args.host.as_str(), args.port), target) {
        Ok(c) => c,
        Err(e) if !args.no_advertise => {
            eprintln!(
                "note: could not bind {}:{} ({e:#}); using an ephemeral port (OSCQuery will \
                 advertise it)",
                args.host, args.port
            );
            ParamClient::new((args.host.as_str(), 0), target)
                .context("binding OSC capture socket")?
        }
        Err(e) => return Err(e).context("binding OSC capture socket"),
    };
    let listen_port = client.local_addr()?.port();
    let advertiser = if args.no_advertise {
        None
    } else {
        match avatar_osc::oscquery::OscQueryAdvertiser::start("avatar-capture", listen_port) {
            Ok(a) => {
                eprintln!(
                    "advertising OSCQuery service '{}' (HTTP :{}) — VRChat discovers it and \
                     sends parameters to :{listen_port}",
                    a.name(),
                    a.http_port()
                );
                Some(a)
            }
            Err(e) => {
                eprintln!("note: OSCQuery advertisement failed ({e:#}); legacy port capture only");
                None
            }
        }
    };
    let mut sink = match &args.output {
        Some(path) => Some(avatar_osc::capture::EventLog::append(path)?),
        None => None,
    };
    eprintln!(
        "capturing VRChat parameters on {}:{listen_port} for {}s — sweep the touchpad and trigger now (make sure OSC is enabled: Action Menu → Options → OSC)…",
        args.host, args.seconds
    );
    let mut cap = avatar_osc::capture::Capture::new();
    let start = Instant::now();
    let deadline = deadline_in(args.seconds);
    let mut nagged = false;
    let mut vrchat_seen = false;
    // With nobody reading stdout, only a raw log gives the session a purpose.
    while !passed(deadline) && (sink.is_some() || !crate::output::stdout_closed()) {
        if let Some(a) = &advertiser {
            for inst in a.vrchat_announcements() {
                if !vrchat_seen {
                    eprintln!("(VRChat's own OSCQuery service is announcing: {inst})");
                    vrchat_seen = true;
                }
            }
        }
        if !nagged && cap.events().is_empty() && start.elapsed() > Duration::from_secs(10) {
            nagged = true;
            eprintln!(
                "no parameters after 10s — check: OSC enabled in VRChat (Action Menu → Options \
                 → OSC → Enabled), an avatar is loaded, and this runs on the same machine as \
                 VRChat. Toggling OSC off/on forces VRChat to re-discover services."
            );
        }
        for update in client.poll()? {
            let e = cap.record(&update.name, update.value);
            if let Some(sink) = &mut sink {
                sink.write(e)?;
            }
            if !args.quiet {
                println!("{:8.3}s {} = {:?}", e.t, e.name, update.value);
            }
        }
        if let Some(sink) = &mut sink {
            sink.flush()?;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let summary = cap.summary();
    if args.json {
        println!("{}", serde_json::to_string_pretty(&summary)?);
    } else {
        print!("{}", avatar_osc::capture::render_summary(&summary));
    }
    if let Some(path) = &args.output {
        eprintln!("raw events: {}", path.display());
    }
    Ok(())
}

#[derive(Args, Debug)]
pub struct OscMonitorArgs {
    /// Address to listen on (VRChat's default OSC-out port is 9001).
    #[arg(long, default_value = "127.0.0.1")]
    host: String,
    /// Port to listen on for VRChat's outgoing parameters.
    #[arg(long, default_value_t = avatar_osc::VRCHAT_SEND_PORT)]
    port: u16,
    /// Stop after this many seconds. Without it, runs until interrupted (Ctrl-C).
    #[arg(long)]
    seconds: Option<u64>,
}

#[derive(Args, Debug)]
pub struct OscQueryArgs {
    /// Path to an avatar's OSC config JSON (VRChat writes these under its OSC/ folder).
    path: PathBuf,
    /// Emit the parsed parameter list as JSON instead of a table.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub struct OscGesturesArgs {
    /// Tick rate in Hz (how often the daemon polls input and sends OSC).
    #[arg(long, default_value_t = 100)]
    hz: u32,
    /// Demo trigger-sweep period, in ticks (a full 0→1→0 pull). Default ~1.2s at 100 Hz.
    #[arg(long, default_value_t = 120)]
    period: u64,
    /// Stop after this many seconds. Without it, runs until interrupted (Ctrl-C).
    #[arg(long)]
    seconds: Option<u64>,
    #[command(flatten)]
    target: OscTarget,
}

/// The moment `seconds` from now, or `None` when that is too far away to represent (i.e. never).
fn deadline_in(seconds: u64) -> Option<Instant> {
    Instant::now().checked_add(Duration::from_secs(seconds))
}

fn passed(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|d| Instant::now() >= d)
}

/// Bind a send-only client (ephemeral local port) aimed at a running VRChat.
fn sender_client(target: &OscTarget) -> Result<ParamClient> {
    ParamClient::sender((target.host.as_str(), target.port)).context("opening OSC send socket")
}

/// Send one avatar parameter to VRChat.
pub fn send(args: &OscSendArgs) -> Result<()> {
    let value = parse_param_value(&args.value, args.value_type)?;
    let client = sender_client(&args.target)?;
    client.send_param(&args.name, value)?;
    println!(
        "sent /avatar/parameters/{} = {value:?} -> {}",
        args.name,
        client.target()
    );
    Ok(())
}

/// Resolve a textual value to a [`ParamValue`], honoring an explicit `--type` or auto-detecting
/// integer → int, `true`/`false` → bool, else float. Integers come first: `1` and `0` are also
/// boolean spellings, but an untyped number means a number.
fn parse_param_value(s: &str, forced: Option<OscValueType>) -> Result<ParamValue> {
    match forced {
        Some(OscValueType::Bool) => Ok(ParamValue::Bool(parse_bool(s)?)),
        Some(OscValueType::Int) => Ok(ParamValue::Int(
            s.parse()
                .with_context(|| format!("'{s}' is not an integer"))?,
        )),
        Some(OscValueType::Float) => Ok(ParamValue::Float(
            s.parse()
                .with_context(|| format!("'{s}' is not a number"))?,
        )),
        None => {
            if let Ok(i) = s.parse::<i32>() {
                Ok(ParamValue::Int(i))
            } else if let Some(b) = parse_bool_opt(s) {
                Ok(ParamValue::Bool(b))
            } else if let Ok(f) = s.parse::<f32>() {
                Ok(ParamValue::Float(f))
            } else {
                bail!("could not parse '{s}' as bool/int/float; pass --type to force a type")
            }
        }
    }
}

/// Send an `/input/<NAME>` axis or button, picking the kind from the canonical name.
pub fn input(args: &OscInputArgs) -> Result<()> {
    let client = sender_client(&args.target)?;
    if let Some(axis) = InputAxis::from_name(&args.name) {
        let v: f32 = args
            .value
            .parse()
            .with_context(|| format!("axis value '{}' must be a float in -1..1", args.value))?;
        // The range VRChat accepts; reported as sent.
        let v = v.clamp(-1.0, 1.0);
        client.send_axis(axis, v)?;
        println!("sent /input/{} = {v}", axis.name());
    } else if let Some(button) = InputButton::from_name(&args.name) {
        let pressed = parse_bool(&args.value)?;
        client.send_button(button, pressed)?;
        println!("sent /input/{} = {pressed}", button.name());
    } else {
        bail!(
            "'{}' is not a known VRChat input axis or button (e.g. Vertical, Horizontal, Jump, Voice)",
            args.name
        );
    }
    Ok(())
}

/// Ask VRChat to load a different avatar.
pub fn change(args: &OscChangeArgs) -> Result<()> {
    let client = sender_client(&args.target)?;
    client.send_avatar_change(&args.id)?;
    println!("sent /avatar/change {}", args.id);
    Ok(())
}

/// Listen for the avatar parameters VRChat broadcasts and print each update until the optional
/// time budget elapses (or forever, until Ctrl-C).
pub fn monitor(args: &OscMonitorArgs) -> Result<()> {
    // We only receive here; the send target is unused but the constructor needs one.
    let mut client = ParamClient::new(
        (args.host.as_str(), args.port),
        ("127.0.0.1", avatar_osc::VRCHAT_RECV_PORT),
    )
    .context("binding OSC monitor socket")?;

    match args.seconds {
        Some(s) => println!(
            "listening for VRChat parameters on {}:{} for {s}s…",
            args.host, args.port
        ),
        None => println!(
            "listening for VRChat parameters on {}:{} (Ctrl-C to stop)…",
            args.host, args.port
        ),
    }

    let deadline = args.seconds.and_then(deadline_in);
    while !crate::output::stdout_closed() {
        for update in client.poll()? {
            println!("{} = {:?}", update.name, update.value);
        }
        if passed(deadline) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// Parse an avatar's OSC config JSON and list its `/avatar/parameters/*` entries.
pub fn query(args: &OscQueryArgs) -> Result<()> {
    let config = AvatarConfig::from_path(&args.path)?;
    let params: Vec<_> = config.avatar_parameters().collect();

    if args.json {
        let view: Vec<_> = params.iter().map(|p| param_json(p)).collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "name": config.name,
                "parameters": view,
            }))?
        );
        return Ok(());
    }

    println!("OSC config: {}", config.name);
    println!("  {} avatar parameter(s):\n", params.len());
    let (h_name, h_type, h_access) = ("Parameter", "Type", "Access");
    println!("  {h_name:<36} {h_type:<6} {h_access}");
    println!("  {} {} {}", "-".repeat(36), "-".repeat(6), "-".repeat(9));
    for p in &params {
        let name = p.name.as_deref().unwrap_or(&p.full_path);
        let access = access_label(p.access);
        println!("  {name:<36} {:<6} {access}", p.type_tag);
    }
    Ok(())
}

/// Run the analog-gesture daemon. There is no on-device analog input backend headless yet (OpenXR
/// is the production path), so this drives a deterministic synthetic trigger sweep — pull it up in a
/// running VRChat and watch the Fist gesture blend, end-to-end proof of the pipeline.
pub fn gestures(args: &OscGesturesArgs) -> Result<()> {
    use avatar_osc_gestures::{DemoSource, GestureDaemon};

    if args.hz == 0 {
        bail!("--hz must be at least 1");
    }
    let client = sender_client(&args.target)?;
    let mut daemon = GestureDaemon::new(DemoSource::new(args.period));
    let period = Duration::from_secs_f64(1.0 / args.hz as f64);

    println!(
        "gesture daemon (demo): synthesizing a trigger sweep at {} Hz -> {} \
         (real input backend: OpenXR, pending)",
        args.hz,
        client.target()
    );
    match args.seconds {
        Some(s) => {
            println!("running for {s}s…");
            daemon.run_for(&client, period, Duration::from_secs(s))?;
            println!("done.");
            Ok(())
        }
        None => {
            println!("running until interrupted (Ctrl-C)…");
            daemon.run(&client, period)
        }
    }
}

/// The schema part of a parameter's JSON.
fn param_json(p: &AvatarParam) -> serde_json::Value {
    serde_json::json!({
        "name": p.name,
        "full_path": p.full_path,
        "type": p.type_tag,
        "readable": p.access.is_readable(),
        "writable": p.access.is_writable(),
    })
}

#[derive(Args, Debug)]
pub struct OscDiscoverArgs {
    /// How long to listen for answers, in seconds.
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u64).range(1..=60))]
    seconds: u64,
    /// Show the parameters of the service with this name, or the only one containing it.
    /// Without it, the only VRChat client found is shown.
    #[arg(long)]
    service: Option<String>,
    /// Skip mDNS and ask the OSCQuery HTTP server on this port.
    #[arg(long, conflicts_with_all = ["seconds", "service"])]
    port: Option<u16>,
    /// Host of that server.
    #[arg(long, default_value = "127.0.0.1", requires = "port")]
    host: String,
    /// Emit JSON instead of tables.
    #[arg(long)]
    json: bool,
}

/// A service and what it answered to the handshake.
struct Discovered {
    name: String,
    /// Its HTTP and OSC endpoints.
    endpoints: Result<(SocketAddr, SocketAddr)>,
}

/// List OSCQuery services and one's live avatar parameters.
pub fn discover(args: &OscDiscoverArgs) -> Result<()> {
    let services = match args.port {
        Some(port) => vec![probe(&args.host, port)?],
        None => browse(Duration::from_secs(args.seconds))?,
    };
    let chosen = if args.port.is_some() {
        services.first()
    } else {
        choose(&services, args.service.as_deref())?
    };
    // Fetched before printing, reported after: the listing is worth having either way.
    let tree = chosen.map(|s| match &s.endpoints {
        Ok((http, _)) => discover::fetch_tree(*http, discover::HTTP_TIMEOUT)
            .map(|tree| (s, tree))
            .with_context(|| format!("reading the parameters of {}", printable(&s.name))),
        Err(e) => bail!("{} did not answer: {e:#}", printable(&s.name)),
    });
    let shown = tree.as_ref().and_then(|t| t.as_ref().ok());
    if args.json {
        print_discovered_json(&services, shown)?;
    } else {
        print_discovered(&services, shown);
    }
    tree.transpose().map(|_| ())
}

/// The service at a known address, without mDNS.
fn probe(host: &str, port: u16) -> Result<Discovered> {
    let mut addrs: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .with_context(|| format!("resolving {host}"))?
        .collect();
    addrs.sort_by_key(SocketAddr::is_ipv6);
    let service = discover::Service {
        name: format!("{host}:{port}"),
        http: addrs,
    };
    let (http, info) = discover::resolve(&service, discover::HTTP_TIMEOUT)
        .with_context(|| format!("no OSCQuery service at {host}:{port}"))?;
    let osc = info.osc_addr(http);
    Ok(Discovered {
        name: info.name.unwrap_or(service.name),
        endpoints: Ok((http, osc)),
    })
}

fn browse(window: Duration) -> Result<Vec<Discovered>> {
    eprintln!("looking for OSCQuery services for {}s…", window.as_secs());
    let found = discover::browse(window)
        .context("browsing over mDNS; with a known HTTP port, --port skips this")?;
    // All at once, so that dead services cost one timeout between them.
    Ok(std::thread::scope(|scope| {
        let asked: Vec<_> = found
            .into_iter()
            .map(|service| {
                let name = service.name.clone();
                let answer =
                    scope.spawn(move || discover::resolve(&service, discover::HTTP_TIMEOUT));
                (name, answer)
            })
            .collect();
        asked
            .into_iter()
            .map(|(name, answer)| Discovered {
                name,
                endpoints: match answer.join() {
                    Ok(answer) => answer.map(|(http, info)| (http, info.osc_addr(http))),
                    Err(_) => Err(anyhow::anyhow!("the request panicked")),
                },
            })
            .collect()
    }))
}

/// The service to show: the one `wanted` names, else the only VRChat client.
fn choose<'a>(services: &'a [Discovered], wanted: Option<&str>) -> Result<Option<&'a Discovered>> {
    let Some(wanted) = wanted else {
        let mut clients = services
            .iter()
            .filter(|s| discover::is_vrchat_name(&s.name));
        let first = clients.next();
        return Ok(first.filter(|_| clients.next().is_none()));
    };
    let wanted = wanted.to_lowercase();
    let name = |s: &Discovered| s.name.to_lowercase();
    if let Some(exact) = services.iter().find(|s| name(s) == wanted) {
        return Ok(Some(exact));
    }
    let matches: Vec<_> = services
        .iter()
        .filter(|s| name(s).contains(&wanted))
        .collect();
    match matches[..] {
        [one] => Ok(Some(one)),
        _ => {
            let names: Vec<String> = services.iter().map(|s| printable(&s.name)).collect();
            bail!(
                "{} services match '{wanted}'; found: {}",
                matches.len(),
                if names.is_empty() {
                    "none".into()
                } else {
                    names.join(", ")
                }
            )
        }
    }
}

type Shown<'a> = Option<&'a (&'a Discovered, Vec<AvatarParam>)>;

/// The loaded avatar's blueprint id, if the tree says.
fn avatar_id(tree: &[AvatarParam]) -> Option<&str> {
    let change = tree
        .iter()
        .find(|p| p.full_path == avatar_osc::AVATAR_CHANGE)?;
    match change.value.first()? {
        OscValue::String(id) if !id.is_empty() => Some(id),
        _ => None,
    }
}

fn print_discovered_json(services: &[Discovered], shown: Shown) -> Result<()> {
    let list: Vec<_> = services
        .iter()
        .map(|s| {
            let endpoints = s.endpoints.as_ref();
            serde_json::json!({
                "name": s.name,
                "vrchat": discover::is_vrchat_name(&s.name),
                "http": endpoints.ok().map(|e| e.0.to_string()),
                "osc": endpoints.ok().map(|e| e.1.to_string()),
                "error": endpoints.err().map(|e| format!("{e:#}")),
            })
        })
        .collect();
    let shown = shown.map(|(service, tree)| {
        let params: Vec<_> = tree
            .iter()
            .filter(|p| p.is_avatar_parameter())
            .map(|p| {
                let mut json = param_json(p);
                json["value"] = serde_json::json!(p.value.first());
                json
            })
            .collect();
        serde_json::json!({
            "service": service.name,
            "avatar": avatar_id(tree),
            "parameters": params,
        })
    });
    let report = serde_json::json!({ "services": list, "selected": shown });
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

fn print_discovered(services: &[Discovered], shown: Shown) {
    println!("{} OSCQuery service(s)", services.len());
    for s in services {
        let name = printable(&s.name);
        match &s.endpoints {
            Ok((http, osc)) => println!("  {name:<36} http {http}  osc {osc}"),
            Err(e) => println!("  {name:<36} no answer: {}", printable(&format!("{e:#}"))),
        }
    }
    let Some((service, tree)) = shown else {
        if !services.is_empty() {
            println!("\npass --service NAME to see one's parameters");
        } else {
            println!("(is OSC enabled in VRChat? Action Menu → Options → OSC)");
        }
        return;
    };
    let params: Vec<_> = tree.iter().filter(|p| p.is_avatar_parameter()).collect();
    println!("\n{}", printable(&service.name));
    if let Some(id) = avatar_id(tree) {
        println!("  avatar {}", printable(id));
    }
    println!("  {} avatar parameter(s):\n", params.len());
    let (h_name, h_type, h_access) = ("Parameter", "Type", "Access");
    println!("  {h_name:<36} {h_type:<6} {h_access:<10} Value");
    println!(
        "  {} {} {} {}",
        "-".repeat(36),
        "-".repeat(6),
        "-".repeat(10),
        "-".repeat(9)
    );
    for p in params {
        let name = printable(p.name.as_deref().unwrap_or(&p.full_path));
        let value = match p.value.first() {
            Some(OscValue::Bool(b)) => b.to_string(),
            Some(OscValue::Int(i)) => i.to_string(),
            Some(OscValue::Float(f)) => f.to_string(),
            Some(OscValue::String(s)) => printable(s),
            None => "-".into(),
        };
        let (tag, access) = (printable(&p.type_tag), access_label(p.access));
        println!("  {name:<36} {tag:<6} {access:<10} {value}");
    }
}

/// Text from the network with its control characters replaced, so that it cannot drive the terminal.
fn printable(s: &str) -> String {
    s.replace(char::is_control, "\u{fffd}")
}

/// A compact label for an OSCQuery access mode.
fn access_label(access: avatar_osc::Access) -> &'static str {
    match (access.is_readable(), access.is_writable()) {
        (true, true) => "read/write",
        (true, false) => "read",
        (false, true) => "write",
        (false, false) => "none",
    }
}
