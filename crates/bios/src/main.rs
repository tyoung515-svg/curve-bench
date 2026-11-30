//! `cb-bios`: generate layouts from IFR text, decode a saved settings variable, pick a layout.
//! Read only. The `read` command talks to real firmware and needs an elevated process; it is
//! for the bench PC, not for tests.

use cb_bios::{decode_with, generate, DecodeOptions, GenOptions, IfrDoc, Layout, LayoutSet};
use std::process::ExitCode;

const USAGE: &str = "\
cb-bios <command>

  gen-layout <ifr.txt | setup-module.efi> --bios-version <v> [--board <model>]... [--vendor <v>] [--out <file>]
             [--lang en-US] [--verify <feature>]... [--verify-setting \"<form>|<prompt>\"]... [--verify-note <text>]
      Build a layout from IFRExtractor-RS text output, or straight from the raw .efi setup module.
  decode <layout.json> <variable.bin> [--cores <n>] [--no-settings] [--compact]
      Decode a saved VARSTORE_OCMR_SETTINGS_NAME dump to BiosTune JSON.
  select [--layouts <dir>] --vendor <v> --board <model> --bios <version>
      Print the matching layout id, or 'not mapped'.
  layouts [--layouts <dir>]
      List the known layouts.
  read <layout.json> --out <file>
      Read the live variable through the OS firmware interface (needs elevation; read only).
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("cb-bios: {e}");
            ExitCode::from(1)
        }
    }
}

struct Args<'a> {
    pos: Vec<&'a str>,
    opts: Vec<(&'a str, Option<&'a str>)>,
}

/// Flags that take a value.
const VALUE_FLAGS: [&str; 12] =
    ["--bios-version", "--board", "--vendor", "--out", "--verify", "--verify-setting", "--verify-note", "--cores", "--layouts", "--bios", "--family", "--lang"];

fn parse<'a>(args: &'a [String]) -> Result<Args<'a>, String> {
    let mut pos = Vec::new();
    let mut opts = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a.starts_with("--") {
            if VALUE_FLAGS.contains(&a) {
                let v = args.get(i + 1).ok_or_else(|| format!("{a} needs a value"))?;
                opts.push((a, Some(v.as_str())));
                i += 2;
                continue;
            }
            opts.push((a, None));
        } else {
            pos.push(a);
        }
        i += 1;
    }
    Ok(Args { pos, opts })
}

impl<'a> Args<'a> {
    fn one(&self, k: &str) -> Option<&'a str> {
        self.opts.iter().rev().find(|(n, _)| *n == k).and_then(|(_, v)| *v)
    }
    fn all(&self, k: &str) -> Vec<&'a str> {
        self.opts.iter().filter(|(n, _)| *n == k).filter_map(|(_, v)| *v).collect()
    }
    fn flag(&self, k: &str) -> bool {
        self.opts.iter().any(|(n, _)| *n == k)
    }
}

fn run(raw: &[String]) -> Result<(), String> {
    let cmd = raw.first().map(String::as_str).unwrap_or("");
    let a = parse(if raw.is_empty() { raw } else { &raw[1..] })?;
    match cmd {
        "gen-layout" => gen_layout(&a),
        "decode" => decode_cmd(&a),
        "select" => select_cmd(&a),
        "layouts" => layouts_cmd(&a),
        "read" => read_cmd(&a),
        "" | "help" | "--help" | "-h" => {
            print!("{USAGE}");
            Ok(())
        }
        other => Err(format!("unknown command '{other}'\n\n{USAGE}")),
    }
}

fn gen_layout(a: &Args) -> Result<(), String> {
    let ifr_path = a.pos.first().ok_or("gen-layout needs the IFR text file")?;
    let version = a.one("--bios-version").ok_or("gen-layout needs --bios-version")?;
    let raw = std::fs::read(ifr_path).map_err(|e| format!("{ifr_path}: {e}"))?;
    let doc = if raw.starts_with(b"MZ") {
        // a raw PE/EFI setup module: read the IFR natively
        cb_bios::efi::parse_efi_for_var(&raw, a.one("--lang").unwrap_or("en-US"), cb_bios::layout::OCMR_VAR).map_err(|e| format!("{ifr_path}: {e}"))?
    } else {
        IfrDoc::parse(&String::from_utf8_lossy(&raw))
    };
    let mut o = GenOptions::asus(version);
    if let Some(v) = a.one("--vendor") {
        o.vendor = v.to_string();
    }
    if let Some(f) = a.one("--family") {
        o.family = f.to_string();
    }
    o.boards = a.all("--board").into_iter().map(str::to_string).collect();
    let mut layout = generate(&doc, &o).map_err(|e| e.to_string())?;
    layout.verified.features = a.all("--verify").into_iter().map(str::to_string).collect();
    for s in a.all("--verify-setting") {
        let (form, prompt) = s.split_once('|').ok_or_else(|| format!("--verify-setting needs \"form|prompt\", got '{s}'"))?;
        layout.verified.settings.push((form.to_string(), prompt.to_string()));
    }
    if let Some(n) = a.one("--verify-note") {
        layout.verified.note = n.to_string();
    }
    let json = layout.to_json();
    match a.one("--out") {
        Some(p) => std::fs::write(p, json).map_err(|e| format!("{p}: {e}"))?,
        None => print!("{json}"),
    }
    eprintln!(
        "layout {}: {} questions, var {} id 0x{:X} size 0x{:X}, co={} shaper={} pbo={}, {} warning(s)",
        layout.id,
        layout.questions.len(),
        layout.var.name,
        layout.var.id,
        layout.var.size,
        layout.co.is_some(),
        layout.shaper.is_some(),
        layout.pbo.is_some(),
        layout.warnings.len()
    );
    for w in &layout.warnings {
        eprintln!("  warning: {w}");
    }
    Ok(())
}

fn load_layout(path: &str) -> Result<Layout, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    Layout::from_json(&text).map_err(|e| format!("{path}: {e}"))
}

fn decode_cmd(a: &Args) -> Result<(), String> {
    let lp = a.pos.first().ok_or("decode needs <layout.json> <variable.bin>")?;
    let bp = a.pos.get(1).ok_or("decode needs <layout.json> <variable.bin>")?;
    let layout = load_layout(lp)?;
    let data = std::fs::read(bp).map_err(|e| format!("{bp}: {e}"))?;
    let cores = match a.one("--cores") {
        Some(c) => Some(c.parse::<usize>().map_err(|_| format!("--cores '{c}' is not a number"))?),
        None => None,
    };
    let opts = DecodeOptions { read_at: None, cores, settings: !a.flag("--no-settings") };
    let tune = decode_with(&layout, &data, &opts);
    let json = if a.flag("--compact") { serde_json::to_string(&tune) } else { serde_json::to_string_pretty(&tune) };
    println!("{}", json.map_err(|e| e.to_string())?);
    Ok(())
}

fn layout_set(a: &Args) -> Result<LayoutSet, String> {
    match a.one("--layouts") {
        Some(d) => LayoutSet::from_dir(std::path::Path::new(d)),
        None => LayoutSet::embedded(),
    }
}

fn select_cmd(a: &Args) -> Result<(), String> {
    let set = layout_set(a)?;
    let vendor = a.one("--vendor").ok_or("select needs --vendor")?;
    let board = a.one("--board").ok_or("select needs --board")?;
    let bios = a.one("--bios").ok_or("select needs --bios")?;
    match set.select(vendor, board, bios) {
        Some(l) => println!("{}", l.id),
        None => println!("not mapped"),
    }
    Ok(())
}

fn layouts_cmd(a: &Args) -> Result<(), String> {
    for l in layout_set(a)?.all() {
        println!("{}  vendor={}  boards={:?}  var={}  size=0x{:X}", l.id, l.vendor, l.boards, l.var.name, l.var.size);
    }
    Ok(())
}

fn read_cmd(a: &Args) -> Result<(), String> {
    let layout = load_layout(a.pos.first().ok_or("read needs <layout.json>")?)?;
    let out = a.one("--out").ok_or("read needs --out <file>")?;
    let src = cb_bios::source::native_source().ok_or("no native firmware source on this OS")?;
    eprintln!("reading {} {{{}}} via {}", layout.var.name, layout.var.guid, src.describe());
    let data = src.read(&layout.var.name, &layout.var.guid).map_err(|e| e.to_string())?;
    std::fs::write(out, &data).map_err(|e| format!("{out}: {e}"))?;
    eprintln!("wrote {} bytes to {out}", data.len());
    Ok(())
}
