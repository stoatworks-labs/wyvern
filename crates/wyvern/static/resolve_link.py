#!/usr/bin/env python3
"""Wyvern's link to DaVinci Resolve.

    resolve_link.py <request.json>

Wyvern writes a request, runs this with Resolve's own Python (or any Python that can
load Resolve's scripting module) and reads the one line this prints that starts
WYVERN-RESULT. Nothing here decides anything: it does what the request says, through
Resolve's scripting API, and says what happened.

Requests ("do"):
  status   which Resolve this is, the project library it has open, the libraries it
           knows, the project that is open. Changes nothing.
  build    open the project library asked for (a local one, a project server, or the
           Blackmagic Cloud library Resolve is signed in to), open or create the project,
           bring the session's files into the media pool, and build its timeline: every
           clip on its track at its time of day, markers where something was found.
"""
import json
import os
import sys
import traceback


class Fail(Exception):
    pass


def connect():
    try:
        import DaVinciResolveScript as dvr
    except Exception as e:  # noqa: BLE001
        raise Fail("Resolve's scripting module could not be loaded (%s). Is DaVinci Resolve installed on this computer?" % e)
    resolve = dvr.scriptapp("Resolve")
    if resolve is None:
        raise Fail("DaVinci Resolve is not answering. Start it and, in Preferences > System > General, set "
                   "\"External scripting using\" to Local.")
    return resolve


def lib_words(d):
    d = d or {}
    kind = "project server" if d.get("DbType") == "PostgreSQL" else "local library"
    return "%s '%s'%s" % (kind, d.get("DbName", "?"), " at %s" % d["IpAddress"] if d.get("IpAddress") else "")


def status(resolve):
    pm = resolve.GetProjectManager()
    cur = pm.GetCurrentProject()
    return {
        "ok": True,
        "product": resolve.GetProductName(),
        "version": resolve.GetVersionString(),
        "library": pm.GetCurrentDatabase(),
        "libraries": pm.GetDatabaseList(),
        "folder": pm.GetCurrentFolder(),
        "project": cur.GetName() if cur else None,
        "projects": pm.GetProjectListInCurrentFolder(),
    }


def open_library(pm, req, notes):
    """The project library the request asks for, opened if it is not the one open."""
    kind = req.get("library") or "current"
    cur = pm.GetCurrentDatabase() or {}
    if kind in ("current", "cloud"):
        return cur
    want = {"DbType": "Disk" if kind == "disk" else "PostgreSQL", "DbName": (req.get("library_name") or "").strip()}
    if not want["DbName"]:
        raise Fail("Name the project library to use.")
    if kind == "server" and (req.get("server") or "").strip():
        want["IpAddress"] = req["server"].strip()
    same = (cur.get("DbType") == want["DbType"] and cur.get("DbName") == want["DbName"]
            and ("IpAddress" not in want or cur.get("IpAddress") == want["IpAddress"]))
    if same:
        return cur
    known = pm.GetDatabaseList() or []
    match = [d for d in known if d.get("DbType") == want["DbType"] and d.get("DbName") == want["DbName"]
             and ("IpAddress" not in want or d.get("IpAddress") == want["IpAddress"])]
    if not match:
        raise Fail("Resolve does not know the %s. Connect to it once in Resolve's Project Manager; it knows: %s."
                   % (lib_words(want), "; ".join(lib_words(d) for d in known) or "none"))
    # switching closes the open project: it is saved first
    if pm.GetCurrentProject():
        pm.SaveProject()
    if not pm.SetCurrentDatabase(match[0]):
        raise Fail("Resolve would not switch to the %s." % lib_words(want))
    notes.append("Switched Resolve from the %s to the %s." % (lib_words(cur), lib_words(want)))
    return pm.GetCurrentDatabase()


def open_folder(pm, path):
    pm.GotoRootFolder()
    for part in [p.strip() for p in (path or "").split("/") if p.strip()]:
        if not pm.OpenFolder(part):
            if not (pm.CreateFolder(part) and pm.OpenFolder(part)):
                raise Fail("Resolve could not open or make the folder '%s' in the project library." % part)


def open_project(resolve, pm, req, notes):
    """(project, how it was got: open, loaded, created, from a project file)."""
    name = (req.get("project") or "").strip()
    if not name:
        raise Fail("Name the Resolve project.")
    cur = pm.GetCurrentProject()
    if req.get("library") == "cloud":
        media = (req.get("cloud_media") or "").strip()
        if not media:
            raise Fail("A Blackmagic Cloud project needs a folder on this computer for its media.")
        key = lambda n, fallback: getattr(resolve, n, fallback)  # noqa: E731
        sync = {"proxy": key("CLOUD_SYNC_PROXY_ONLY", 1), "all": key("CLOUD_SYNC_PROXY_AND_ORIG", 2)}.get(req.get("cloud_sync"), key("CLOUD_SYNC_NONE", 0))
        settings = {key("CLOUD_SETTING_PROJECT_NAME", "projectName"): name, key("CLOUD_SETTING_PROJECT_MEDIA_PATH", "projectMediaPath"): media,
                    key("CLOUD_SETTING_IS_COLLAB", "isCollab"): bool(req.get("cloud_collab")), key("CLOUD_SETTING_SYNC_MODE", "syncMode"): sync}
        if cur and cur.GetName() == name:
            return cur, "open"
        if cur:
            pm.SaveProject()
        p = pm.LoadCloudProject(settings)
        if p:
            return p, "loaded"
        p = pm.CreateCloudProject(settings)
        if not p:
            raise Fail("Resolve could not open or create the Blackmagic Cloud project '%s'. Sign in to Blackmagic Cloud in "
                       "Resolve and open the cloud project library there first." % name)
        return p, "created"
    open_folder(pm, req.get("folder"))
    here = pm.GetProjectListInCurrentFolder() or []
    if cur and cur.GetName() == name and name in here:
        return cur, "open"
    if cur:
        pm.SaveProject()
    if name in here:
        p = pm.LoadProject(name)
        if not p:
            raise Fail("Resolve could not open the project '%s' (is it open on another computer without collaboration?)." % name)
        return p, "loaded"
    template = (req.get("template") or "").strip()
    if template:
        if not os.path.isfile(template):
            raise Fail("The project file to start from is not there: %s" % template)
        if not pm.ImportProject(template, name):
            raise Fail("Resolve could not bring in the project file %s." % template)
        p = pm.LoadProject(name)
        if not p:
            raise Fail("The project file was brought in, but '%s' would not open." % name)
        notes.append("The project was started from %s." % os.path.basename(template))
        return p, "from a project file"
    p = pm.CreateProject(name)
    if not p:
        raise Fail("Resolve could not create the project '%s'." % name)
    return p, "created"


def number(v):
    try:
        return float(v)
    except Exception:  # noqa: BLE001
        return None


def setting(project, key):
    """One project setting. Resolve 21 gives them all at once; older ones a key at a time."""
    try:
        return (project.GetSettings() or {}).get(key)
    except Exception:  # noqa: BLE001
        return project.GetSetting(key)


def set_settings(project, values):
    try:
        return bool(project.SetSettings(values))
    except Exception:  # noqa: BLE001
        return all([bool(project.SetSetting(k, v)) for k, v in values.items()])


def match_rate(project, tl, fresh, notes):
    """A project's frame rate cannot change once it has timelines: say so, do not build a wrong one."""
    want = float(tl["fps"])
    have = number(str(setting(project, "timelineFrameRate") or "").replace("DF", "").strip())
    if have is not None and abs(have - want) < 0.01:
        return
    if fresh or int(project.GetTimelineCount() or 0) == 0:
        if set_settings(project, {"timelineFrameRate": "%g" % want}):
            set_settings(project, {"timelineResolutionWidth": str(int(tl["width"])), "timelineResolutionHeight": str(int(tl["height"]))})
            return
    raise Fail("The project '%s' runs at %s frames a second and this session is %g; a project's rate cannot change once it has "
               "timelines. Use a project of its own for it." % (project.GetName(), setting(project, "timelineFrameRate"), want))


def sub_bin(mp, folder, name):
    for f in folder.GetSubFolderList() or []:
        if f.GetName() == name:
            return f
    made = mp.AddSubFolder(folder, name)
    if not made:
        raise Fail("Resolve could not make the bin '%s'." % name)
    return made


def bring_in(mp, bin_, tl, notes):
    """Every file of the timeline in the media pool: path -> clip. A file already in its
    bin is used as it is; one that is not on disk is not brought in, and is named."""
    items, missing = {}, []
    by_folder = {}
    for m in tl["media"]:
        if os.path.isfile(m["path"]):
            by_folder.setdefault(m.get("folder") or "media", []).append(m["path"])
        else:
            missing.append(m["path"])
    for folder, paths in sorted(by_folder.items()):
        b = sub_bin(mp, bin_, folder)
        have = {}
        for clip in b.GetClipList() or []:
            have[clip.GetClipProperty("File Path")] = clip
        need = [p for p in paths if p not in have]
        if need:
            mp.SetCurrentFolder(b)
            got = mp.ImportMedia(need) or []
            for clip in got:
                have[clip.GetClipProperty("File Path")] = clip
            # where Resolve writes a path another way, the order it was asked in says which is which
            if len(got) == len(need):
                for p, clip in zip(need, got):
                    have.setdefault(p, clip)
        for p in paths:
            if p in have:
                items[p] = have[p]
            else:
                missing.append(p)
    if missing:
        notes.append("Not brought in (not on disk, or Resolve would not read them): %s" % ", ".join(os.path.basename(p) for p in missing))
    return items, missing


def find_timeline(project, name):
    for k in range(1, int(project.GetTimelineCount()) + 1):
        t = project.GetTimelineByIndex(k)
        if t and t.GetName() == name:
            return t
    return None


def source_range(item, c, tfps):
    """Where a clip starts and ends in its own file, counted in the file's own frames as
    Resolve counts them; the end is the frame after the last one used."""
    cfps = number(item.GetClipProperty("FPS")) or 0
    if cfps <= 0:
        return int(c["start_frame"]), int(c["end_frame"]), 1
    first = int(round(c["offset"] * cfps))
    last = first + int(round(c["frames"] / tfps * cfps))
    total = number(item.GetClipProperty("Frames"))
    if total and total > first:
        last = min(last, int(total))
    return first, last, max(1, int(round(cfps / tfps)))


def place(mp, t, item, c, kind, track, record, tfps):
    """One clip's picture (kind 1) or sound (kind 2) on a track. Where Resolve counts the
    last frame in, it is taken off again."""
    first, last, step = source_range(item, c, tfps)
    if last <= first:
        return False
    info = {"mediaPoolItem": item, "startFrame": first, "endFrame": last, "mediaType": kind, "trackIndex": track, "recordFrame": record}
    got = [g for g in (mp.AppendToTimeline([info]) or []) if g]
    if not got:
        return False
    try:
        over = int(got[0].GetDuration()) - int(c["frames"])
    except Exception:  # noqa: BLE001
        over = 0
    if over == 1 and last - step > first:
        t.DeleteClips(got, False)
        got = [g for g in (mp.AppendToTimeline([dict(info, endFrame=last - step)]) or []) if g]
    return bool(got)


def place_still(mp, t, item, c, track, record):
    """A still, for as long as it is wanted. Resolve lays a still no longer than its own
    standard length and scripting cannot stretch one, so it is laid end to end and the
    pieces folded into one clip."""
    frames = int(c["frames"])
    piece = lambda at, n: {"mediaPoolItem": item, "startFrame": 0, "endFrame": n, "mediaType": 1, "trackIndex": track, "recordFrame": record + at}  # noqa: E731
    got = [g for g in (mp.AppendToTimeline([piece(0, frames)]) or []) if g]
    if not got:
        return False
    laid = int(got[0].GetDuration())
    if laid >= frames - 1:
        return True
    if laid <= 0:
        return False
    more = [piece(at, min(laid, frames - at)) for at in range(laid, frames, laid)]
    rest = [g for g in (mp.AppendToTimeline(more) or []) if g]
    if len(rest) != len(more):
        return False
    t.CreateCompoundClip(got + rest, {"name": os.path.splitext(c["name"])[0][:60], "startTimecode": "00:00:00:00"})
    return True


def build_timeline(resolve, project, req, notes):
    tl = req["timeline"]
    tfps = float(tl["fps"])
    mp = project.GetMediaPool()
    bin_ = mp.GetRootFolder()
    for part in req.get("bin") or ["Wyvern"]:
        bin_ = sub_bin(mp, bin_, part)
    old = find_timeline(project, tl["name"])
    if old and not req.get("replace"):
        return {"name": tl["name"], "status": "there already", "clips": 0}
    items, missing = bring_in(mp, bin_, tl, notes)
    if old:
        mp.DeleteTimelines([old])
        notes.append("The timeline that was there was replaced.")
    mp.SetCurrentFolder(bin_)
    t = mp.CreateEmptyTimeline(tl["name"])
    if not t:
        raise Fail("Resolve could not make the timeline '%s'." % tl["name"])
    project.SetCurrentTimeline(t)
    if not t.SetStartTimecode(tl["start_timecode"]):
        notes.append("The timeline's start timecode could not be set to %s." % tl["start_timecode"])
    first = int(t.GetStartFrame())
    # a track of picture that brings its sound with it has that sound on A1; the sound
    # tracks come after it
    own_sound = [v for v in tl["video"] if v.get("sound")]
    a_base = 1 if own_sound else 0
    while t.GetTrackCount("video") < len(tl["video"]):
        if not t.AddTrack("video"):
            break
    while t.GetTrackCount("audio") < len(tl["audio"]) + a_base:
        if not t.AddTrack("audio", "stereo"):
            break
    if own_sound:
        t.SetTrackName("audio", 1, own_sound[0]["name"])
    placed, failed = 0, []

    def lay(track, kinds):
        """kinds: (1 for picture or 2 for sound, track number) pairs for every clip of the track."""
        n = 0
        for c in track["clips"]:
            item = items.get(c["path"])
            record = first + int(c["record_frame"]) - int(tl["start_frame"])
            if not item:
                ok = False
            elif c.get("still"):
                ok = place_still(mp, t, item, c, kinds[0][1], record)
            else:
                ok = all([place(mp, t, item, c, kind, k, record, tfps) for kind, k in kinds])
            if ok:
                n += 1
            else:
                failed.append(c["name"])
        return n

    for v in tl["video"]:
        t.SetTrackName("video", v["index"], v["name"])
        placed += lay(v, [(1, int(v["index"]))] + ([(2, 1)] if v.get("sound") and v is own_sound[0] else []))
    for a in tl["audio"]:
        k = int(a["index"]) + a_base
        t.SetTrackName("audio", k, a["name"])
        placed += lay(a, [(2, k)])
    # tracks are switched off last: a clip cannot be laid on some switched-off tracks
    for v in tl["video"]:
        if not v.get("enabled", True):
            t.SetTrackEnable("video", v["index"], False)
    for a in tl["audio"]:
        if not a.get("enabled", True):
            t.SetTrackEnable("audio", int(a["index"]) + a_base, False)
    marked = 0
    for m in tl.get("markers") or []:
        if t.AddMarker(int(m["frame"]), m.get("colour") or "Blue", m["name"][:120], m.get("note") or "", max(1, int(m.get("frames") or 1)), "wyvern"):
            marked += 1
    if failed:
        notes.append("Not placed: %s" % ", ".join(sorted(set(failed))))
    return {"name": tl["name"], "status": "built" if not failed else "built, with pieces missing", "clips": placed, "not_placed": sorted(set(failed)),
            "missing": [os.path.basename(p) for p in missing], "markers": marked, "tracks": {"video": int(t.GetTrackCount("video")), "audio": int(t.GetTrackCount("audio"))}}


def build(resolve, req):
    notes = []
    pm = resolve.GetProjectManager()
    lib = open_library(pm, req, notes)
    project, how = open_project(resolve, pm, req, notes)
    match_rate(project, req["timeline"], how == "created", notes)
    made = build_timeline(resolve, project, req, notes)
    saved = bool(pm.SaveProject())
    out = {"ok": True, "version": resolve.GetVersionString(), "library": lib, "project": project.GetName(), "project_was": how, "timeline": made, "saved": saved, "notes": notes}
    export = (req.get("export") or "").strip()
    if export:
        os.makedirs(os.path.dirname(export) or ".", exist_ok=True)
        out["exported"] = export if pm.ExportProject(project.GetName(), export, False) else None
        if not out["exported"]:
            notes.append("The project file could not be written to %s." % export)
    return out


def main():
    try:
        with open(sys.argv[1]) as fh:
            req = json.load(fh)
        resolve = connect()
        out = status(resolve) if req.get("do") == "status" else build(resolve, req)
    except Fail as e:
        out = {"ok": False, "error": str(e)}
    except Exception as e:  # noqa: BLE001
        out = {"ok": False, "error": "%s: %s" % (type(e).__name__, e), "trace": traceback.format_exc()[-1500:]}
    print("WYVERN-RESULT " + json.dumps(out))


if __name__ == "__main__":
    main()
