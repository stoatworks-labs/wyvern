//! Transcodes: an ffmpeg preset run over a recording's first readable copy, written
//! into the show folder on the same storage location as that copy.

use crate::db::{self, i, s};
use crate::jobs::{self, Job};
use crate::{convert, scheme, storage, Ctx};
use anyhow::{anyhow, bail, Result};
use serde_json::json;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::Stdio;

/// Split an argument string the way a shell would, honouring quotes.
pub fn split_args(v: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut any = false;
    for ch in v.chars() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None if ch == '"' || ch == '\'' => {
                quote = Some(ch);
                any = true;
            }
            None if ch.is_whitespace() => {
                if !cur.is_empty() || any {
                    out.push(std::mem::take(&mut cur));
                    any = false;
                }
            }
            None => cur.push(ch),
        }
    }
    if !cur.is_empty() || any {
        out.push(cur);
    }
    out
}

pub fn run(ctx: &Ctx, job: &Job) -> Result<()> {
    let asset_id = job.asset_id.ok_or_else(|| anyhow!("no recording"))?;
    let preset_id = job.ref_id.ok_or_else(|| anyhow!("no preset"))?;
    let set = |status: &str, out: Option<&str>, err: Option<&str>| {
        let _ = db::exec(
            &ctx.db(),
            "INSERT INTO transcodes (asset_id, preset_id, status, out_path, error, at) VALUES (?,?,?,?,?,?)
             ON CONFLICT(asset_id, preset_id) DO UPDATE SET status=excluded.status, out_path=excluded.out_path, error=excluded.error, at=excluded.at",
            &[json!(asset_id), json!(preset_id), json!(status), json!(out), json!(err), json!(db::now())],
        );
    };
    let res = (|| -> Result<(String, Option<String>)> {
        let (asset, preset, src, out) = {
            let c = ctx.db();
            let a = db::must(&c, "SELECT * FROM assets WHERE id=?", &[json!(asset_id)], "recording")?;
            let show = db::must(&c, "SELECT * FROM shows WHERE id=?", &[a["show_id"].clone()], "show")?;
            let p = db::must(&c, "SELECT * FROM transcode_presets WHERE id=?", &[json!(preset_id)], "preset")?;
            // Work from a copy on mounted storage, never from the card.
            let copy = db::q(
                &c,
                "SELECT c.path, l.path AS root FROM asset_copies c JOIN storage_locations l ON l.id=c.location_id
                 WHERE c.asset_id=? AND c.status IN ('verified','copied') AND l.kind NOT IN ('cloud','rclone') ORDER BY c.step",
                &[json!(asset_id)],
            )?
            .into_iter()
            .find(|cp| PathBuf::from(s(cp, "path")).is_file())
            .ok_or_else(|| anyhow!("no copy on mounted storage to transcode from: offload it first"))?;
            let rel = scheme::transcode_rel(&c, &a, &show, &p)?;
            // where all Wyvern makes goes (a cache, when the cascade starts with one), else beside the copy read
            let out = storage::work_root(&c, &show)?.unwrap_or_else(|| PathBuf::from(s(&copy, "root")).join(s(&show, "folder_name"))).join(rel);
            (a, p, PathBuf::from(s(&copy, "path")), out)
        };
        set("running", None, None);
        // What the preset wants done about colour, as filters ahead of its own.
        let mut args = split_args(&s(&preset, "args"));
        let (mut cwd, mut note) = (None, None);
        if s(&asset, "kind") == "video" && !args.iter().any(|a| a == "-vn") {
            if let Some(plan) = convert::plan(ctx, &asset, &src, &preset["colour"])? {
                args = convert::merge_args(args, &plan.vf)?;
                cwd = plan.cwd;
                note = Some(plan.note);
            }
        }
        std::fs::create_dir_all(out.parent().unwrap())?;
        let tmp = out.with_file_name(format!(".{}.part.{}", out.file_stem().unwrap_or_default().to_string_lossy(), s(&preset, "ext").trim_start_matches('.')));
        let mut cmd = crate::tool_cmd("ffmpeg")?;
        if let Some(dir) = &cwd {
            cmd.current_dir(dir);
        }
        let mut child = cmd
            .args(["-hide_banner", "-nostdin", "-loglevel", "error", "-y", "-i"])
            .arg(&src)
            .args(args)
            .args(["-progress", "pipe:1", "-nostats"])
            .arg(&tmp)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let mut errpipe = child.stderr.take().unwrap();
        let errthread = std::thread::spawn(move || {
            let mut t = String::new();
            let _ = errpipe.read_to_string(&mut t);
            t
        });
        let total = asset["duration"].as_f64().unwrap_or(0.0).max(0.001);
        let label = format!("{} → {}", s(&asset, "file_name"), s(&preset, "name"));
        for line in BufReader::new(child.stdout.take().unwrap()).lines().map_while(|l| l.ok()) {
            if let Some(us) = line.strip_prefix("out_time_us=").and_then(|v| v.parse::<f64>().ok()) {
                jobs::progress(ctx, job.id, us / 1e6 / total, &label);
            }
            if ctx.cancelled(job.id) {
                let _ = child.kill();
            }
        }
        let status = child.wait()?;
        let err = errthread.join().unwrap_or_default();
        if ctx.cancelled(job.id) {
            let _ = std::fs::remove_file(&tmp);
            bail!("cancelled");
        }
        if !status.success() {
            let _ = std::fs::remove_file(&tmp);
            bail!("ffmpeg: {}", err.lines().last().unwrap_or("failed").trim());
        }
        // a transcode made before is not written over: if this one is not the same, that one is kept beside it
        let note = match (note, crate::keep::replace(&tmp, &out)?.said(&out.file_name().unwrap_or_default().to_string_lossy())) {
            (Some(note), Some(said)) => Some(format!("{note} {said}")),
            (note, said) => note.or(said),
        };
        let _ = i(&asset, "id");
        Ok((out.to_string_lossy().to_string(), note))
    })();
    match res {
        Ok((out, note)) => {
            set("done", Some(&out), None);
            let _ = db::exec(&ctx.db(), "UPDATE transcodes SET note=? WHERE asset_id=? AND preset_id=?", &[json!(note), json!(asset_id), json!(preset_id)]);
            Ok(())
        }
        Err(e) => {
            set(if e.to_string() == "cancelled" { "cancelled" } else { "failed" }, None, Some(&e.to_string()));
            Err(e)
        }
    }
}
