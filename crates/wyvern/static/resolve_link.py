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
           Then read the timeline back and say where it is not what was asked for.
  check    read a timeline that is already there back against the request. Opens
           nothing, builds nothing, saves nothing.
  marks    put the In and Out marks back on the timelines listed that have none.
           Marks that are there are left, whatever they are. Saves if it set any.

What a real Resolve does that its documentation does not say, and this allows for
(found on a two-day job in Resolve Studio 21.1, on a Blackmagic Cloud project):
  - a still is laid at Resolve's standard still length whatever length is asked for;
  - track switches only take on the Edit page, and only read true on the open timeline;
  - a marker's frame is counted from the start of the timeline;
  - folding clips into one clears the timeline's in and out marks;
  - a restart of Resolve was seen to clear the in and out marks of 78 timelines of 80:
    what they were is kept by Wyvern, and "marks" puts them back;
  - when the link to a cloud or server library goes, Resolve goes on answering and does
    less than it is asked with no error (a card "missing", a property read back as
    nothing, a project file half written): so the library is asked for before and
    after each step, and the first step found to have run without one stops the rest;
  - a script that is killed leaves its timeline half built, so a timeline carries a
    marker saying whether Wyvern finished it;
  - saving the "Untitled Project" Resolve opens when it starts brings up its "Save
    Current Project" dialog, and the script waits on it until somebody answers: that
    project is never saved by Wyvern, and is let go unsaved only when it is empty.
"""
import json
import os
import re
import sys
import time
import traceback

BUILDING = "wyvern:building"
BUILT = "wyvern:built"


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


def quiet(fn, *args, default=None):
    """A call some versions of Resolve do not have, or refuse: its answer, or the default."""
    try:
        return fn(*args)
    except Exception:  # noqa: BLE001
        return default


def lib_words(d):
    d = d or {}
    kind = "project server" if d.get("DbType") == "PostgreSQL" else "local library"
    return "%s '%s'%s" % (kind, d.get("DbName", "?"), " at %s" % d["IpAddress"] if d.get("IpAddress") else "")


def library(pm, when):
    """Resolve still has its project library. When the link to a cloud or server library
    goes, Resolve goes on answering and does less than it is asked, with no error: so it
    is asked before and after each step, and the first step found to have run without a
    library stops everything after it."""
    d = quiet(pm.GetCurrentDatabase)
    if not (isinstance(d, dict) and d.get("DbName")):
        raise Fail("Resolve has lost its project library (asked %s, it gave %r). It goes on answering without one and does "
                   "less than it is asked, so nothing more was asked of it. Look at Resolve: whether it is signed in, and "
                   "whether the network or the project server is there. Then send this session again." % (when, d))
    return d


def mark_range(tl):
    """Where the In and Out marks go: around the whole of what was asked for, in frames
    from the start of the timeline."""
    return [0, max(0, int(tl["frames"]) - 1)]


def have_marks(t):
    """The timeline's In and Out marks as [in, out], or None if it has neither."""
    fn = getattr(t, "GetMarkInOut", None)
    m = ((quiet(fn, default={}) if fn else {}) or {}).get("video") or {}
    return [m.get("in"), m.get("out")] if ("in" in m or "out" in m) else None


def set_marks(t, want):
    fn = getattr(t, "SetMarkInOut", None)
    ok = bool(fn and quiet(fn, int(want[0]), int(want[1]), "all"))
    return ok and have_marks(t) == [int(want[0]), int(want[1])]


def status(resolve):
    pm = resolve.GetProjectManager()
    cur = pm.GetCurrentProject()
    lib = quiet(pm.GetCurrentDatabase)
    return {
        "ok": True,
        "product": resolve.GetProductName(),
        "version": resolve.GetVersionString(),
        "library": lib,
        "library_ok": bool(isinstance(lib, dict) and lib.get("DbName")),
        "libraries": pm.GetDatabaseList(),
        "folder": pm.GetCurrentFolder(),
        "project": cur.GetName() if cur else None,
        "projects": pm.GetProjectListInCurrentFolder(),
        "page": quiet(resolve.GetCurrentPage),
        "timelines": int(quiet(cur.GetTimelineCount, default=0) or 0) if cur else None,
    }


# the project Resolve opens when it starts, never saved: saving it brings up Resolve's
# "Save Current Project" dialog, which waits for somebody at Resolve. Saved, it takes
# another name ("Untitled Project 1" is somebody's saved project, and is saved as any).
UNTITLED = "Untitled Project"


def unsaved(project):
    return (quiet(project.GetName, default="") or "") == UNTITLED


def empty(project):
    """No timelines and nothing in the media pool: closing it loses nothing."""
    if quiet(project.GetTimelineCount, default=1):
        return False
    pool = quiet(project.GetMediaPool)
    root = quiet(pool.GetRootFolder) if pool else None
    if root is None:
        return False
    return not (quiet(root.GetClipList, default=[1]) or quiet(root.GetSubFolderList, default=[1]))


def may_close(pm, req, why):
    """Resolve has one project open at a time. Opening another closes the one that is
    open, which may be somebody's live job: only when the request says it may. Resolve's
    own untitled project, with nothing in it, is nobody's job: it is closed unsaved."""
    cur = pm.GetCurrentProject()
    if not cur:
        return
    if unsaved(cur):
        if empty(cur):
            return
        raise Fail("Resolve has '%s' open, never saved, with work in it, and %s would close it. Nothing was changed. Save it "
                   "under a name in Resolve (or close it there), and send this again." % (cur.GetName(), why))
    if req.get("take_over"):
        return
    raise Fail("Resolve has the project '%s' open, and %s would close it. Nothing was changed. Open the project for this show in "
               "Resolve yourself, or let Wyvern change what Resolve has open (Hand-off, DaVinci Resolve, \"May close the "
               "project that is open\")." % (cur.GetName(), why))


def put_away(pm):
    """Save the open project before Resolve closes it, unless it is the untitled one
    may_close let go: that would wait on Resolve's save dialog."""
    cur = pm.GetCurrentProject()
    if cur and not unsaved(cur):
        pm.SaveProject()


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
    # switching closes the open project: only if that is allowed, and it is saved first
    may_close(pm, req, "switching to the %s" % lib_words(want))
    put_away(pm)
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
        may_close(pm, req, "opening the Blackmagic Cloud project '%s'" % name)
        put_away(pm)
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
    if cur and cur.GetName() == name and name not in here:
        # Resolve lists a project it has just made only once it has been saved: the open
        # one has this show's name, so saving it is saving the show's own project
        pm.SaveProject()
        here = pm.GetProjectListInCurrentFolder() or []
    if cur and cur.GetName() == name and name in here:
        return cur, "open"
    may_close(pm, req, "opening '%s'" % name)
    put_away(pm)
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


def made_by(t):
    """built: Wyvern finished this timeline. building: Wyvern started it and did not
    finish. None: it carries no mark of Wyvern's."""
    marks = quiet(t.GetMarkers, default={}) or {}
    tags = [str((m or {}).get("customData") or "") for m in marks.values()]
    return "built" if BUILT in tags else "building" if BUILDING in tags else None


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


def plan(tl):
    """Every clip of the request as a row of what is to lie where: one row for a clip's
    picture, one for its sound. A track of picture that brings its sound with it has
    that sound on A1, and the sound tracks come after it."""
    own_sound = [v for v in tl["video"] if v.get("sound")]
    a_base = 1 if own_sound else 0
    rows = []
    for v in tl["video"]:
        for n, c in enumerate(v["clips"]):
            rows.append({"kind": "video", "track": int(v["index"]), "clip": c, "who": ("video", int(v["index"]), n)})
            if v.get("sound") and v is own_sound[0] and not c.get("still"):
                rows.append({"kind": "audio", "track": 1, "clip": c, "who": ("video", int(v["index"]), n)})
    for a in tl["audio"]:
        for n, c in enumerate(a["clips"]):
            rows.append({"kind": "audio", "track": int(a["index"]) + a_base, "clip": c, "who": ("audio", int(a["index"]), n)})
    return rows, a_base, own_sound


def lay_rows(mp, t, rows, items, first, tl, tfps, quirk):
    """One track's rows of one kind, in one call to Resolve where it will take them so
    (each call is a round trip, and on a cloud project Resolve's window is frozen for
    it). Gives back the rows that could not be laid."""
    todo, failed = [], []
    for r in rows:
        c = r["clip"]
        item = items.get(c["path"])
        if not item:
            failed.append(r)
            continue
        a, b, step = source_range(item, c, tfps)
        if quirk.get("end_counts") and b - step > a:
            b -= step
        if b <= a:
            failed.append(r)
            continue
        info = {"mediaPoolItem": item, "startFrame": a, "endFrame": b, "mediaType": 1 if r["kind"] == "video" else 2, "trackIndex": r["track"],
                "recordFrame": first + int(c["record_frame"]) - int(tl["start_frame"])}
        todo.append((r, info, step))
    if not todo:
        return failed

    def over_by_one(got, group):
        """For the clips that run at the timeline's own rate: is each a frame longer than asked?"""
        return [quiet(g.GetDuration, default=0) - int(r["clip"]["frames"]) == 1 for g, (r, _, step) in zip(got, group) if step == 1]

    got = mp.AppendToTimeline([info for _, info, _ in todo]) or []
    whole = len(got) == len(todo) and all(got)
    if whole and "end_counts" not in quirk:
        told = over_by_one(got, todo)
        if told and all(told):
            # this Resolve counts a clip's last frame in: take what was laid off, and lay each a frame shorter
            quirk["end_counts"] = True
            t.DeleteClips(got, False)
            return failed + lay_rows(mp, t, [r for r, _, _ in todo], items, first, tl, tfps, quirk)
        if told:
            quirk["end_counts"] = False
    if whole:
        return failed
    # not all of them took: off with what did, and one at a time, to know which
    laid = [g for g in got if g]
    if laid:
        t.DeleteClips(laid, False)
    for r, info, step in todo:
        one = [g for g in (mp.AppendToTimeline([info]) or []) if g]
        if one and "end_counts" not in quirk and over_by_one(one, [(r, info, step)]) == [True] and info["endFrame"] - step > info["startFrame"]:
            quirk["end_counts"] = True
            t.DeleteClips(one, False)
            one = [g for g in (mp.AppendToTimeline([dict(info, endFrame=info["endFrame"] - step)]) or []) if g]
        if not one:
            failed.append(r)
    return failed


def lay_still(mp, t, item, c, track, record, bin_):
    """A still, for as long as it is wanted. Resolve lays a still at its own standard
    length whatever is asked and scripting cannot trim one, so it is laid end to end and
    the pieces folded into one clip. The last piece is a whole one too: the frames it
    runs past the end are given back (None if it could not be laid)."""
    frames = int(c["frames"])
    piece = lambda at, n: {"mediaPoolItem": item, "startFrame": 0, "endFrame": n, "mediaType": 1, "trackIndex": track, "recordFrame": record + at}  # noqa: E731
    got = [g for g in (mp.AppendToTimeline([piece(0, frames)]) or []) if g]
    if not got:
        return None
    laid = int(got[0].GetDuration())
    if laid <= 0:
        t.DeleteClips(got, False)
        return None
    if laid >= frames:
        return laid - frames
    more = [piece(at, laid) for at in range(laid, frames, laid)]
    rest = [g for g in (mp.AppendToTimeline(more) or []) if g]
    if len(rest) != len(more):
        t.DeleteClips(got + rest, False)
        return None
    end = int(quiet(rest[-1].GetEnd, default=record + laid * (len(more) + 1)))
    # the folded clip goes into the bin that is current: the session's, not wherever Resolve was left
    mp.SetCurrentFolder(bin_)
    t.CreateCompoundClip(got + rest, {"name": os.path.splitext(c["name"])[0][:60], "startTimecode": "00:00:00:00"})
    return max(0, end - (record + frames))


def set_switches(resolve, t, tl, a_base):
    """Switch off the tracks that are to be off, and read every switch back. Resolve
    only takes a switch on the Edit page, and gives no error on another."""
    quiet(resolve.OpenPage, "edit")
    want = [("video", int(v["index"]), v["name"], bool(v.get("enabled", True))) for v in tl["video"]]
    want += [("audio", int(a["index"]) + a_base, a["name"], bool(a.get("enabled", True))) for a in tl["audio"]]
    for kind, k, _, on in want:
        if not on:
            t.SetTrackEnable(kind, k, False)

    def wrong():
        out = []
        for kind, k, name, on in want:
            have = quiet(t.GetIsTrackEnabled, kind, k)
            if have is not None and bool(have) != on:
                out.append((kind, k, name, on))
        return out

    bad = wrong()
    if bad:
        # a switch that reads one thing and is another: off, on, then as wanted
        quiet(resolve.OpenPage, "edit")
        for kind, k, _, on in bad:
            t.SetTrackEnable(kind, k, not on)
            t.SetTrackEnable(kind, k, on)
        bad = wrong()
    return {"off": [name for _, _, name, on in want if not on], "not_as_asked": [name for _, _, name, _ in bad]}


def read_back(t, tl, rows, a_base, tfps, skip=()):
    """What lies on the timeline against what was asked for: every clip's start, end,
    file and place in its file. Must be asked while the timeline is the open one."""
    first = int(t.GetStartFrame())
    wrong, ok, seen = [], 0, 0
    by_track = {}
    for r in rows:
        if id(r) in skip:
            continue
        by_track.setdefault((r["kind"], r["track"]), []).append(r)
    for (kind, k), want in sorted(by_track.items()):
        have = {}
        for it in quiet(t.GetItemListInTrack, kind, k, default=[]) or []:
            have[int(it.GetStart())] = it
        seen += len(have)
        label = "%s%d" % ("V" if kind == "video" else "A", k)
        for r in want:
            c = r["clip"]
            start = first + int(c["record_frame"]) - int(tl["start_frame"])
            it = have.pop(start, None)
            if it is None:
                wrong.append("%s: %s is not at its place" % (label, c["name"]))
                continue
            end, frames = int(it.GetEnd()), int(c["frames"])
            if c.get("still"):
                good = end >= start + frames - 1
            else:
                good = abs(end - (start + frames)) <= 1
            if not good:
                wrong.append("%s: %s is %d frames long, not %d" % (label, c["name"], end - start, frames))
                continue
            if not c.get("still"):
                pool = quiet(it.GetMediaPoolItem)
                path = quiet(pool.GetClipProperty, "File Path") if pool else None
                if path and os.path.basename(path) != os.path.basename(c["path"]):
                    wrong.append("%s: %s is %s on the timeline" % (label, c["name"], os.path.basename(path)))
                    continue
                left = quiet(it.GetLeftOffset)
                if left is not None and abs(float(left) - c["offset"] * tfps) > 2:
                    wrong.append("%s: %s starts %.2f s into its file, not %.2f" % (label, c["name"], float(left) / tfps, c["offset"]))
                    continue
            ok += 1
        for start in sorted(have):
            wrong.append("%s: something Wyvern did not ask for, at frame %d" % (label, start - first))
    tc = quiet(t.GetStartTimecode)
    if tc and str(tc).replace(";", ":") != str(tl["start_timecode"]).replace(";", ":"):
        wrong.append("the timeline starts at %s, not %s" % (tc, tl["start_timecode"]))
    names = [("video", int(v["index"]), v["name"]) for v in tl["video"]] + [("audio", int(a["index"]) + a_base, a["name"]) for a in tl["audio"]]
    for kind, k, name in names:
        have = quiet(t.GetTrackName, kind, k)
        if have is not None and have != name:
            wrong.append("%s%d is named '%s', not '%s'" % ("V" if kind == "video" else "A", k, have, name))
    return {"asked": sum(len(v) for v in by_track.values()), "as_asked": ok, "on_timeline": seen, "wrong": wrong[:20], "more_wrong": max(0, len(wrong) - 20)}


def backup(pm, project, req, notes, why):
    """A project file written before something of the project is thrown away."""
    path = (req.get("backup") or "").strip()
    if not path:
        return
    os.makedirs(os.path.dirname(path) or ".", exist_ok=True)
    pm.SaveProject()
    if pm.ExportProject(project.GetName(), path, False):
        notes.append("Before %s the project was written to %s." % (why, path))
    elif not req.get("replace_without_backup"):
        raise Fail("The project could not be written to %s before %s, so nothing was changed." % (path, why))


def same_lut(have, *want):
    """Resolve gives a LUT on a node as a path relative to its LUT folders, or as it was
    set: two are the same LUT when their file names are. A grade's LUT goes by its path
    and by its own name, which is what it is called once it is among Resolve's LUTs."""
    def key(p):
        # a copy put beside another of the same name, "name (2).cube", is the same LUT
        stem, ext = os.path.splitext(os.path.basename(p or "").lower())
        return re.sub(r" \(\d+\)$", "", stem) + ext
    h = key(have)
    return any(h == key(w) for w in want if w or not h)


def lut_folders():
    """The folders Resolve reads LUTs from, on this computer, that are there (or those
    WYVERN_RESOLVE_LUTS names, for a stand-in)."""
    if os.environ.get("WYVERN_RESOLVE_LUTS"):
        dirs = os.environ["WYVERN_RESOLVE_LUTS"].split(os.pathsep)
    elif sys.platform == "darwin":
        dirs = ["/Library/Application Support/Blackmagic Design/DaVinci Resolve/LUT",
                os.path.expanduser("~/Library/Application Support/Blackmagic Design/DaVinci Resolve/LUT")]
    elif sys.platform.startswith("win"):
        dirs = [os.path.join(os.environ.get("PROGRAMDATA", "C:\\ProgramData"), "Blackmagic Design", "DaVinci Resolve", "Support", "LUT"),
                os.path.join(os.environ.get("APPDATA", ""), "Blackmagic Design", "DaVinci Resolve", "Support", "LUT")]
    else:
        dirs = ["/opt/resolve/LUT", os.path.expanduser("~/.local/share/DaVinciResolve/LUT")]
    return [d for d in dirs if d and os.path.isdir(d)]


def among_resolves_luts(project, src, name):
    """Resolve takes a LUT only from its own LUT folders. A LUT from anywhere else is copied
    into a folder "Wyvern" in the first of them that can be written to, under its own name;
    a different file already there under that name is kept, and this one takes a name of
    its own beside it. Gives the copy's path, or None."""
    name = os.path.basename(name or src)
    try:
        with open(src, "rb") as f:
            data = f.read()
    except OSError:
        return None
    for top in lut_folders():
        here = os.path.join(top, "Wyvern")
        stem, ext = os.path.splitext(name)
        for n in range(1, 50):
            dst = os.path.join(here, name if n == 1 else "%s (%d)%s" % (stem, n, ext))
            try:
                if os.path.isfile(dst):
                    with open(dst, "rb") as f:
                        if f.read() == data:
                            return dst
                    continue
                os.makedirs(here, exist_ok=True)
                with open(dst, "xb") as f:
                    f.write(data)
                quiet(project.RefreshLUTList)
                return dst
            except OSError:
                break
    return None


def grade_clips(project, t, grades, was=None, notes=None):
    """Set the camera grades on the clips of a timeline: each clip whose file has one gets
    its CDL and LUT on its first node, the CDL before the LUT as Resolve applies them. A
    clip with a LUT on that node that Wyvern did not put there (not the one it last sent,
    nor the one it sends now) is left alone. Only first layers: nothing is added."""
    out = {"graded": 0, "left": [], "failed": []}
    if not grades:
        return out
    was = was or {}
    copied = {}
    quiet(project.RefreshLUTList)
    for k in range(1, int(t.GetTrackCount("video")) + 1):
        for it in t.GetItemListInTrack("video", k) or []:
            mpi = quiet(it.GetMediaPoolItem)
            path = quiet(mpi.GetClipProperty, "File Path", default="") if mpi else ""
            g = grades.get(path)
            if not g:
                continue
            name = os.path.basename(path)
            graph = quiet(it.GetNodeGraph)
            if graph is None:
                out["failed"].append("%s: Resolve gave no node graph" % name)
                continue
            have = quiet(graph.GetLUT, 1, default="") or ""
            before = was.get(path) or {}
            if have and not same_lut(have, g.get("lut"), g.get("lut_name"), before.get("lut"), before.get("lut_name")):
                out["left"].append("%s: it has the LUT %s, which Wyvern did not put there" % (name, os.path.basename(have)))
                continue
            lut = g.get("lut") or ""
            ok_lut = True
            if lut or have:
                ok_lut = bool(quiet(graph.SetLUT, 1, lut)) and same_lut(quiet(graph.GetLUT, 1, default="") or "", lut, g.get("lut_name"))
                if not ok_lut and lut:
                    # from outside Resolve's LUT folders: put among them, and set from there
                    there = copied.get(lut) or among_resolves_luts(project, lut, g.get("lut_name"))
                    if there:
                        copied[lut] = there
                        ok_lut = bool(quiet(graph.SetLUT, 1, there)) and same_lut(quiet(graph.GetLUT, 1, default="") or "", there)
            ok_cdl = bool(quiet(it.SetCDL, {"NodeIndex": "1", "Slope": g["slope"], "Offset": g["offset"], "Power": g["power"], "Saturation": g["saturation"]}))
            if ok_lut and ok_cdl:
                out["graded"] += 1
            else:
                out["failed"].append("%s: Resolve did not take the %s" % (name, "LUT" if not ok_lut else "CDL"))
    if notes is not None:
        if out["failed"]:
            notes.append("Camera grades not set: %s." % "; ".join(out["failed"][:6]))
        if out["left"]:
            notes.append("Camera grades left alone: %s." % "; ".join(out["left"][:6]))
    return out


def build_timeline(resolve, pm, project, req, notes):
    tl = req["timeline"]
    tfps = float(tl["fps"])
    mp = project.GetMediaPool()
    bin_ = mp.GetRootFolder()
    for part in req.get("bin") or ["Wyvern"]:
        bin_ = sub_bin(mp, bin_, part)
    old = find_timeline(project, tl["name"])
    was = made_by(old) if old else None
    if old and not req.get("replace"):
        if was == "built":
            return {"name": tl["name"], "status": "there already", "clips": 0}
        if was is None:
            return {"name": tl["name"], "status": "there already, and not built by Wyvern: left alone", "clips": 0}
    items, missing = bring_in(mp, bin_, tl, notes)
    if old:
        if was == "building":
            notes.append("A build of this timeline that had stopped half-way was cleared and started again.")
        else:
            backup(pm, project, req, notes, "the timeline was replaced")
            notes.append("The timeline that was there was replaced.")
        mp.DeleteTimelines([old])
    mp.SetCurrentFolder(bin_)
    t = mp.CreateEmptyTimeline(tl["name"])
    if not t:
        raise Fail("Resolve could not make the timeline '%s'." % tl["name"])
    project.SetCurrentTimeline(t)
    if not t.SetStartTimecode(tl["start_timecode"]):
        notes.append("The timeline's start timecode could not be set to %s." % tl["start_timecode"])
    first = int(t.GetStartFrame())
    flagged = bool(quiet(t.AddMarker, 0, "Cream", "Wyvern is building this timeline", "If this is still here, the build did not finish.", 1, BUILDING))
    rows, a_base, own_sound = plan(tl)
    while t.GetTrackCount("video") < len(tl["video"]):
        if not t.AddTrack("video"):
            break
    while t.GetTrackCount("audio") < len(tl["audio"]) + a_base:
        if not t.AddTrack("audio", "stereo"):
            break
    if own_sound:
        t.SetTrackName("audio", 1, own_sound[0]["name"])
    for v in tl["video"]:
        t.SetTrackName("video", v["index"], v["name"])
    for a in tl["audio"]:
        t.SetTrackName("audio", int(a["index"]) + a_base, a["name"])
    quirk, lost, overhangs = {}, [], []
    groups = {}
    for r in rows:
        groups.setdefault((r["kind"], r["track"]), []).append(r)
    for (kind, k), group in sorted(groups.items(), key=lambda g: (g[0][0] != "video", g[0][1])):
        plain = [r for r in group if not r["clip"].get("still")]
        lost += lay_rows(mp, t, plain, items, first, tl, tfps, quirk)
        for r in group:
            c = r["clip"]
            if not c.get("still"):
                continue
            item = items.get(c["path"])
            over = lay_still(mp, t, item, c, k, first + int(c["record_frame"]) - int(tl["start_frame"]), bin_) if item else None
            if over is None:
                lost.append(r)
            elif over > 0:
                overhangs.append({"name": c["name"], "track": "V%d" % k, "frames": over})
        if not flagged:
            flagged = bool(quiet(t.AddMarker, 0, "Cream", "Wyvern is building this timeline", "If this is still here, the build did not finish.", 1, BUILDING))
    bad = set(r["who"] for r in lost)
    clips = set(r["who"] for r in rows)
    failed = sorted(set(r["clip"]["name"] for r in lost))
    graded = grade_clips(project, t, req.get("grades") or {}, notes=notes)
    # switches last: a clip cannot be laid on some switched-off tracks
    switches = set_switches(resolve, t, tl, a_base)
    marked = 0
    for n, m in enumerate(tl.get("markers") or []):
        if t.AddMarker(max(1, int(m["frame"])), m.get("colour") or "Blue", m["name"][:120], m.get("note") or "", max(1, int(m.get("frames") or 1)), "wyvern:m:%d" % n):
            marked += 1
    # In and Out marks around what was asked for. After the clips: folding clips into one clears them.
    marks = {"asked": mark_range(tl)}
    marks["set"] = set_marks(t, marks["asked"])
    if not marks["set"]:
        notes.append("The In and Out marks could not be set around the programme.")
    if marked < len(tl.get("markers") or []):
        notes.append("%d of %d markers were placed." % (marked, len(tl.get("markers") or [])))
    back = read_back(t, tl, rows, a_base, tfps, skip=set(id(r) for r in lost))
    if failed:
        notes.append("Not placed: %s" % ", ".join(failed))
    if overhangs:
        worst = max(o["frames"] for o in overhangs)
        notes.append("%d still%s run%s on past the end by up to %.1f s: Resolve lays a still at one length and scripting cannot trim it. "
                     "The timeline is that much longer than what was asked for: trim the still by hand, or mark the out point where the "
                     "programme ends before rendering.%s" % (len(overhangs), "" if len(overhangs) == 1 else "s", "s" if len(overhangs) == 1 else "", worst / tfps,
                                                              " The In and Out marks are set around what was asked for: a render of the marked range ends where the programme does." if marks["set"] else ""))
    if switches["not_as_asked"]:
        notes.append("These tracks would not switch as asked: %s. Check them on the Edit page." % ", ".join(switches["not_as_asked"]))
    if back["wrong"]:
        notes.append("Read back from Resolve, it is not all as asked: %s%s" % ("; ".join(back["wrong"][:6]), "; and more" if len(back["wrong"]) + back["more_wrong"] > 6 else ""))
    # the last act: this timeline is finished, as far as Wyvern could finish it
    done = "%s, %d clips" % (time.strftime("%Y-%m-%d %H:%M"), len(clips) - len(bad))
    if not (flagged and quiet(t.UpdateMarkerCustomData, 0, BUILT)):
        quiet(t.DeleteMarkerByCustomData, BUILDING)
        quiet(t.AddMarker, 0, "Cream", "Built by Wyvern", done, 1, BUILT)
    status = "built"
    if failed:
        status = "built, with pieces missing"
    elif back["wrong"] or switches["not_as_asked"]:
        status = "built, but not all as asked"
    return {"name": tl["name"], "status": status, "clips": len(clips) - len(bad), "not_placed": failed, "missing": [os.path.basename(p) for p in missing], "markers": marked, "marks": marks,
            "tracks": {"video": int(t.GetTrackCount("video")), "audio": int(t.GetTrackCount("audio"))}, "switches": switches, "read_back": back, "overhangs": overhangs,
            "end_counts": bool(quirk.get("end_counts")), "sound_fps": sound_fps(items, tl), "graded": graded}


def sound_fps(items, tl):
    """What Resolve says the frame rate of a sound-only file is: worth knowing, because
    a clip's place in its file is counted at that rate."""
    for m in tl["media"]:
        if m["path"].lower().endswith((".wav", ".aif", ".aiff", ".flac", ".mp3")) and m["path"] in items:
            return str(quiet(items[m["path"]].GetClipProperty, "FPS", default=""))
    return None


def build(resolve, req):
    notes = []
    pm = resolve.GetProjectManager()
    library(pm, "before anything was done")
    lib = open_library(pm, req, notes)
    project, how = open_project(resolve, pm, req, notes)
    library(pm, "after the project was opened")
    match_rate(project, req["timeline"], how == "created", notes)
    made = build_timeline(resolve, pm, project, req, notes)
    library(pm, "after the timeline was built and before the project was saved")
    saved = bool(pm.SaveProject())
    library(pm, "after the project was saved")
    if not saved:
        # a step that did less than it was asked: nothing after it is done
        raise Fail("The timeline '%s' is in Resolve (%s) and Resolve did not save the project. Nothing after that was done. Look at "
                   "Resolve, save the project there, and send this session again: a timeline Wyvern finished is left as it is." % (made["name"], made["status"]))
    out = {"ok": True, "version": resolve.GetVersionString(), "library": lib, "project": project.GetName(), "project_was": how, "timeline": made, "saved": saved, "notes": notes}
    export = (req.get("export") or "").strip()
    if export:
        os.makedirs(os.path.dirname(export) or ".", exist_ok=True)
        wrote = bool(pm.ExportProject(project.GetName(), export, False))
        try:
            library(pm, "after the project file was written")
        except Fail as e:
            raise Fail("%s The project file at %s was written while the library was gone: it may be half a file, do not use it." % (e, export))
        out["exported"] = export if wrote and os.path.isfile(export) and os.path.getsize(export) > 0 else None
        if not out["exported"]:
            notes.append("The project file could not be written to %s." % export)
    return out


def check(resolve, req):
    """Read a timeline back against the request. The project must be the one that is
    open: nothing is opened, built or saved. The timeline is made the open one, because
    Resolve only reads switches truly there."""
    pm = resolve.GetProjectManager()
    cur = pm.GetCurrentProject()
    name = (req.get("project") or "").strip()
    if not cur or cur.GetName() != name:
        raise Fail("The project '%s' is not the one open in Resolve (%s is). Open it there to have it read back."
                   % (name, "'%s'" % cur.GetName() if cur else "nothing"))
    tl = req["timeline"]
    t = find_timeline(cur, tl["name"])
    if not t:
        return {"ok": True, "project": name, "timeline": {"name": tl["name"], "status": "not there"}}
    cur.SetCurrentTimeline(t)
    quiet(resolve.OpenPage, "edit")
    rows, a_base, _ = plan(tl)
    back = read_back(t, tl, rows, a_base, float(tl["fps"]))
    want = [("video", int(v["index"]), v["name"], bool(v.get("enabled", True))) for v in tl["video"]] + [("audio", int(a["index"]) + a_base, a["name"], bool(a.get("enabled", True))) for a in tl["audio"]]

    def not_as_asked():
        out = []
        for kind, k, tname, on in want:
            have = quiet(t.GetIsTrackEnabled, kind, k)
            if have is not None and bool(have) != on:
                out.append(tname)
        return out

    off = not_as_asked()
    for _ in range(3):
        if not off:
            break
        # a timeline that has only just been made the open one can still read as the one before: wait, and read again
        time.sleep(float(req.get("settle", 0.7)))
        off = not_as_asked()
    marks = quiet(t.GetMarkers, default={}) or {}
    asked, have = mark_range(tl), have_marks(t)
    return {"ok": True, "project": name, "timeline": {"name": tl["name"], "status": "as asked" if not back["wrong"] and not off else "not as asked", "built_by": made_by(t),
                                                      "read_back": back, "switches": {"not_as_asked": off}, "markers": len(marks),
                                                      "marks": {"asked": asked, "have": have, "state": "as set" if have == asked else "gone" if have is None else "moved"}}}


def marks(resolve, req):
    """Put the In and Out marks back on timelines that have lost them. Marks that are
    there, whatever they are, were set or moved by somebody and are left. Only timelines
    of the project that is open, and only ones Wyvern finished: nothing is opened."""
    pm = resolve.GetProjectManager()
    library(pm, "before the marks were looked at")
    cur = pm.GetCurrentProject()
    name = cur.GetName() if cur else None
    out, put = [], 0
    for want in req.get("timelines") or []:
        row = {"name": want["name"], "session": want.get("session")}
        out.append(row)
        if not cur or want.get("project") != name:
            row["state"] = "in another project"
            row["project"] = want.get("project")
            continue
        t = find_timeline(cur, want["name"])
        if not t:
            row["state"] = "not there"
            continue
        if made_by(t) != "built":
            row["state"] = "not finished by Wyvern: left alone"
            continue
        asked = [int(want["in"]), int(want["out"])]
        have = have_marks(t)
        if have is not None:
            row["state"] = "there" if have == asked else "moved by hand: left alone"
            row["have"] = have
            continue
        cur.SetCurrentTimeline(t)
        time.sleep(float(req.get("settle", 1)))
        if set_marks(t, asked):
            row["state"] = "put back"
            put += 1
        else:
            row["state"] = "could not be set"
    saved = None
    if put:
        saved = bool(pm.SaveProject())
        library(pm, "after the marks were put back")
    return {"ok": True, "project": name, "timelines": out, "put_back": put, "saved": saved}


def regrade(resolve, req):
    """Set the camera grades again on timelines Wyvern built, in the project that is open:
    nothing is opened. The project is written to a file first."""
    pm = resolve.GetProjectManager()
    library(pm, "before the grades were set")
    cur = pm.GetCurrentProject()
    name = cur.GetName() if cur else None
    notes, out, done = [], [], 0
    ours = [w for w in req.get("timelines") or [] if cur and w.get("project") == name]
    if ours:
        backup(pm, cur, req, notes, "the grades were set")
    for want in req.get("timelines") or []:
        row = {"name": want["name"], "session": want.get("session")}
        out.append(row)
        if not cur or want.get("project") != name:
            row["state"] = "in another project"
            row["project"] = want.get("project")
            continue
        t = find_timeline(cur, want["name"])
        if not t:
            row["state"] = "not there"
            continue
        if made_by(t) != "built":
            row["state"] = "not finished by Wyvern: left alone"
            continue
        cur.SetCurrentTimeline(t)
        time.sleep(float(req.get("settle", 0.5)))
        got = grade_clips(cur, t, want.get("grades") or {}, want.get("was") or {})
        row.update(got)
        if got["graded"]:
            row["state"] = "graded in part" if got["failed"] else "graded"
        else:
            row["state"] = "not graded" if got["failed"] else "left alone" if got["left"] else "nothing to grade"
        done += got["graded"]
    saved = None
    if done:
        saved = bool(pm.SaveProject())
        library(pm, "after the grades were set")
    return {"ok": True, "project": name, "timelines": out, "clips": done, "saved": saved, "notes": notes}


def main():
    try:
        with open(sys.argv[1], encoding="utf-8") as fh:
            req = json.load(fh)
        resolve = connect()
        do = req.get("do")
        out = status(resolve) if do == "status" else check(resolve, req) if do == "check" else marks(resolve, req) if do == "marks" else regrade(resolve, req) if do == "grade" else build(resolve, req)
    except Fail as e:
        out = {"ok": False, "error": str(e)}
    except Exception as e:  # noqa: BLE001
        out = {"ok": False, "error": "%s: %s" % (type(e).__name__, e), "trace": traceback.format_exc()[-1500:]}
    print("WYVERN-RESULT " + json.dumps(out))


if __name__ == "__main__":
    main()
