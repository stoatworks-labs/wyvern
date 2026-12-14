"""A stand-in for DaVinci Resolve's scripting module, for testing Wyvern's link.

It answers the calls the link makes the way Resolve's documentation says Resolve does,
and where a real Resolve Studio 21.1 was found to do otherwise on a two-day job, the
way it was found to: a still is laid at the standard still length whatever is asked;
a track switch only takes on the Edit page and gives no error on another; a switch
only reads true on the timeline that is open; a marker's frame is counted from the
start of the timeline; folding clips into one clears the in and out marks; switching
library closes the open project. It keeps everything in one JSON file
(WYVERN_FAKE_RESOLVE) so a test can start it in a known state and read back what was
built. It is not Resolve: it proves the link asks for the right things in the right
order, not that Resolve does them.

State file:
  {"libraries": [{"DbType","DbName","IpAddress"?}], "current": 0, "cloud": false,
   "end_frame_counts": false,          # true: endFrame is the last frame used, not the one after
   "page": "edit",                     # the page Resolve is on ("deliver" after a render)
   "still_frames": 125,                # the standard still length
   "frames": {"<file name>": n},       # how many frames a clip says it has
   "hang_after_appends": n,            # AppendToTimeline never comes back after n calls
   "no_marker_on_empty": false,        # true: a marker is refused on a timeline with nothing on it
   "page_stuck": false,                # true: Resolve will not change page
   "lose_library_after_appends": n,    # the link to the project library goes after n calls of AppendToTimeline:
                                       # Resolve goes on answering, saves nothing and writes half a project file
   "library_lost": false,              # true: it has gone already
   "lut_refused": false,               # true: SetLUT answers True and the node keeps what it had (a LUT Resolve cannot find)
   "projects": {"<library key>": {"<folder path>": {"<name>": project}}},
   "open": [library key, folder path, name] or null, "calls": [...]}
  A project with "untitled": true is Resolve's own never-saved one: saving it would bring
  up Resolve's save dialog and wait, so here it is noted ("save_dialog") and refused.
"""
import json
import locale
import os
import time

PATH = os.environ.get("WYVERN_FAKE_RESOLVE", "")


def load():
    with open(PATH, encoding="utf-8") as fh:
        return json.load(fh)


def save(st):
    with open(PATH, "w", encoding="utf-8") as fh:
        json.dump(st, fh, indent=1)


def call(name, *args):
    st = load()
    st.setdefault("calls", []).append([name] + [a for a in args if isinstance(a, (str, int, float, bool))])
    save(st)


def lost(st):
    """The link to the project library has gone. Seen on a cloud project when the venue's network went: no call
    gave an error."""
    n = st.get("lose_library_after_appends")
    return bool(st.get("library_lost")) or (n is not None and st.get("appends", 0) > n)


def key(lib):
    return "%s:%s:%s" % (lib.get("DbType"), lib.get("DbName"), lib.get("IpAddress", ""))


def new_project(name, fps="24"):
    return {"name": name, "settings": {"timelineFrameRate": fps, "timelineResolutionWidth": "1920", "timelineResolutionHeight": "1080"},
            "bins": {"name": "Master", "clips": [], "bins": []}, "timelines": [], "current": None, "saved": 0}


class Item:
    """A clip in the media pool."""

    def __init__(self, path):
        self.path = path

    def fps(self, st):
        """The clip's own frame rate: what the test says, else the project's."""
        rate = (st.get("fps") or {}).get(os.path.basename(self.path))
        return float(rate) if rate else None

    def GetClipProperty(self, name=None):
        if name == "File Path":
            return self.path
        if name == "FPS":
            st = load()
            return "%g" % (self.fps(st) or float(Project(st["open"])._data(st)["settings"]["timelineFrameRate"]))
        if name == "Frames":
            # a sound-only clip gives none
            n = (load().get("frames") or {}).get(os.path.basename(self.path))
            return "" if n is None or self.path.lower().endswith((".wav", ".aif", ".aiff")) else str(n)
        return {"File Path": self.path}

    def GetName(self):
        return os.path.basename(self.path)


class TimelineItem:
    def __init__(self, project, tl, n):
        self.project, self.tl, self.n = project, tl, n

    def _it(self):
        st = load()
        return self.project._timeline(st, self.tl), self.project._timeline(st, self.tl)["items"][self.n]

    def GetDuration(self, subframes=False):
        return self._it()[1]["frames"]

    def GetStart(self, subframes=False):
        return self._it()[1]["record"]

    def GetEnd(self, subframes=False):
        it = self._it()[1]
        return it["record"] + it["frames"]

    def GetLeftOffset(self, subframes=False):
        """How far into its file the clip starts, in timeline frames."""
        st = load()
        it = self.project._timeline(st, self.tl)["items"][self.n]
        tfps = float(self.project._data(st)["settings"]["timelineFrameRate"])
        return int(round(it["start"] * tfps / (Item(it["path"]).fps(st) or tfps)))

    def GetMediaPoolItem(self):
        it = self._it()[1]
        # clips folded into one have no file behind them
        return None if it.get("compound") else Item(it["path"])

    def GetName(self):
        it = self._it()[1]
        return it.get("compound") or os.path.basename(it["path"])

    def _set(self, key, value):
        st = load()
        self.project._timeline(st, self.tl)["items"][self.n][key] = value
        save(st)

    def GetNodeGraph(self, layer=None):
        return Graph(self)

    def SetCDL(self, cdl):
        """One node only, the first; every value three numbers but saturation."""
        if str(cdl.get("NodeIndex")) != "1" or any(len(str(cdl.get(k, "")).split()) != 3 for k in ("Slope", "Offset", "Power")):
            return False
        self._set("cdl", {k: str(cdl[k]) for k in ("Slope", "Offset", "Power", "Saturation")})
        return True


class Graph:
    """A clip's node graph: one node, its LUT kept as it was set."""

    def __init__(self, item):
        self.item = item

    def GetNumNodes(self):
        return 1

    def GetLUT(self, n):
        return self.item._it()[1].get("lut", "") if n == 1 else ""

    def SetLUT(self, n, path):
        """As Resolve 21.1 was found to: a LUT only from its own LUT folders (here those
        WYVERN_RESOLVE_LUTS names), given back relative to the folder it is in."""
        if n != 1:
            return False
        if load().get("lut_refused"):
            return True
        if path and os.path.isabs(path):
            tops = [d for d in os.environ.get("WYVERN_RESOLVE_LUTS", "").split(os.pathsep) if d]
            top = next((d for d in tops if os.path.abspath(path).startswith(os.path.abspath(d) + os.sep)), None)
            if top is None or not os.path.isfile(path):
                return False
            path = os.path.relpath(path, top)
        self.item._set("lut", path)
        return True


class Folder:
    def __init__(self, project, trail):
        self.project, self.trail = project, trail

    def _node(self, st):
        node = self.project._data(st)["bins"]
        for name in self.trail:
            node = [b for b in node["bins"] if b["name"] == name][0]
        return node

    def GetName(self):
        return self.trail[-1] if self.trail else "Master"

    def GetSubFolderList(self):
        return [Folder(self.project, self.trail + [b["name"]]) for b in self._node(load())["bins"]]

    def GetClipList(self):
        return [Item(p) for p in self._node(load())["clips"]]


class MediaPool:
    def __init__(self, project):
        self.project = project
        self.current = []

    def GetRootFolder(self):
        return Folder(self.project, [])

    def AddSubFolder(self, folder, name):
        st = load()
        node = folder._node(st)
        if any(b["name"] == name for b in node["bins"]):
            return None
        node["bins"].append({"name": name, "clips": [], "bins": []})
        save(st)
        return Folder(self.project, folder.trail + [name])

    def SetCurrentFolder(self, folder):
        self.current = list(folder.trail)
        st = load()
        st["pool_bin"] = list(folder.trail)
        save(st)
        return True

    def ImportMedia(self, paths):
        st = load()
        node = Folder(self.project, self.current)._node(st)
        out = []
        for p in paths:
            if os.path.isfile(p) and not p.endswith(".unreadable"):
                node["clips"].append(p)
                out.append(Item(p))
        save(st)
        call("ImportMedia", len(paths))
        return out

    def CreateEmptyTimeline(self, name):
        st = load()
        data = self.project._data(st)
        if any(t["name"] == name for t in data["timelines"]):
            return None
        data["timelines"].append({"name": name, "bin": list(self.current), "start_tc": "01:00:00:00", "start_frame": int(float(data["settings"]["timelineFrameRate"])) * 3600,
                                  "tracks": {"video": [{"name": "Video 1", "enabled": True}], "audio": [{"name": "Audio 1", "enabled": True, "kind": "stereo"}]}, "items": [], "markers": [],
                                  "marks": None})
        save(st)
        return Timeline(self.project, name)

    def DeleteTimelines(self, timelines):
        st = load()
        data = self.project._data(st)
        names = [t.name for t in timelines]
        data["timelines"] = [t for t in data["timelines"] if t["name"] not in names]
        save(st)
        return True

    def AppendToTimeline(self, infos):
        st = load()
        st["appends"] = st.get("appends", 0) + 1
        save(st)
        if st.get("hang_after_appends") is not None and st["appends"] > st["hang_after_appends"]:
            time.sleep(3600)
        data = self.project._data(st)
        tl = self.project._timeline(st, data["current"])
        out = []
        for info in infos:
            kind = {1: "video", 2: "audio"}.get(info.get("mediaType"), "both")
            own = info["endFrame"] - info["startFrame"] + (1 if st.get("end_frame_counts") else 0)
            # a clip at another frame rate plays at its own speed; a still is only as long as Resolve's standard still
            tfps = float(data["settings"]["timelineFrameRate"])
            frames = int(round(own * tfps / (info["mediaPoolItem"].fps(st) or tfps)))
            if info["mediaPoolItem"].path.lower().endswith((".png", ".jpg", ".tif")):
                # whatever length is asked for
                frames = int(st.get("still_frames", 125))
            track = info.get("trackIndex", 1)
            have = len(tl["tracks"]["audio" if kind == "audio" else "video"])
            if frames <= 0 or track < 1 or track > have:
                return []
            tl["items"].append({"path": info["mediaPoolItem"].path, "kind": kind, "track": track, "record": info["recordFrame"], "start": info["startFrame"], "end": info["endFrame"], "frames": frames})
            out.append(TimelineItem(self.project, tl["name"], len(tl["items"]) - 1))
        save(st)
        return out


class Timeline:
    def __init__(self, project, name):
        self.project, self.name = project, name

    def _tl(self, st):
        return self.project._timeline(st, self.name)

    def GetName(self):
        return self.name

    def SetStartTimecode(self, tc):
        st = load()
        tl = self._tl(st)
        h, m, s, f = [int(x) for x in tc.split(":")]
        fps = int(round(float(self.project._data(st)["settings"]["timelineFrameRate"])))
        tl["start_tc"], tl["start_frame"] = tc, ((h * 60 + m) * 60 + s) * fps + f
        save(st)
        return True

    def GetStartFrame(self):
        return self._tl(load())["start_frame"]

    def GetTrackCount(self, kind):
        return len(self._tl(load())["tracks"][kind])

    def AddTrack(self, kind, sub=None):
        st = load()
        tracks = self._tl(st)["tracks"][kind]
        tracks.append({"name": "%s %d" % (kind.title(), len(tracks) + 1), "enabled": True, "kind": sub})
        save(st)
        return True

    def SetTrackName(self, kind, index, name):
        st = load()
        self._tl(st)["tracks"][kind][index - 1]["name"] = name
        save(st)
        return True

    def SetTrackEnable(self, kind, index, on):
        st = load()
        # only on the Edit page does it take; on another it says yes and does nothing
        if st.get("page", "edit") == "edit":
            self._tl(st)["tracks"][kind][index - 1]["enabled"] = bool(on)
            save(st)
        return True

    def GetIsTrackEnabled(self, kind, index):
        st = load()
        # every switch reads off unless this is the timeline that is open
        if self.project._data(st)["current"] != self.name:
            return False
        return bool(self._tl(st)["tracks"][kind][index - 1]["enabled"])

    def GetTrackName(self, kind, index):
        return self._tl(load())["tracks"][kind][index - 1]["name"]

    def GetStartTimecode(self):
        return self._tl(load())["start_tc"]

    def GetItemListInTrack(self, kind, index):
        tl = self._tl(load())
        found = [(it["record"], n) for n, it in enumerate(tl["items"]) if it["track"] == index and it["kind"] == kind]
        return [TimelineItem(self.project, self.name, n) for _, n in sorted(found)]

    def _length(self, tl):
        return max([it["record"] + it["frames"] - tl["start_frame"] for it in tl["items"]] or [0])

    def AddMarker(self, frame, colour, name, note, duration, custom=None):
        st = load()
        tl = self._tl(st)
        fps = float(self.project._data(st)["settings"]["timelineFrameRate"])
        if any(m["frame"] == frame for m in tl["markers"]) or colour not in ("Blue", "Cyan", "Green", "Yellow", "Red", "Pink", "Purple", "Fuchsia", "Rose", "Lavender", "Sky", "Mint", "Lemon", "Sand", "Cocoa", "Cream"):
            return False
        # counted from the start of the timeline: a frame of the day's timecode is hours past its end
        if frame < 0 or frame > self._length(tl) + fps * 3600:
            return False
        if st.get("no_marker_on_empty") and not tl["items"]:
            return False
        tl["markers"].append({"frame": frame, "colour": colour, "name": name, "note": note, "frames": duration, "custom": custom or ""})
        save(st)
        return True

    def GetMarkers(self):
        return {m["frame"]: {"color": m["colour"], "duration": m["frames"], "note": m["note"], "name": m["name"], "customData": m.get("custom", "")} for m in self._tl(load())["markers"]}

    def UpdateMarkerCustomData(self, frame, custom):
        st = load()
        for m in self._tl(st)["markers"]:
            if m["frame"] == frame:
                m["custom"] = custom
                save(st)
                return True
        return False

    def DeleteMarkerByCustomData(self, custom):
        st = load()
        tl = self._tl(st)
        for n, m in enumerate(tl["markers"]):
            if m.get("custom") == custom:
                del tl["markers"][n]
                save(st)
                return True
        return False

    def SetMarkInOut(self, a, b, kind="all"):
        st = load()
        self._tl(st)["marks"] = [a, b]
        save(st)
        return True

    def GetMarkInOut(self):
        marks = self._tl(load()).get("marks")
        return {"video": {"in": marks[0], "out": marks[1]}} if marks else {}

    def DeleteClips(self, items, ripple=False):
        st = load()
        tl = self._tl(st)
        for it in items:
            tl["items"][it.n] = None
        tl["items"] = [x for x in tl["items"] if x is not None]
        save(st)
        return True

    def CreateCompoundClip(self, items, info=None):
        st = load()
        tl = self._tl(st)
        parts = [tl["items"][it.n] for it in items]
        # only pieces that sit end to end on one track make one clip
        parts.sort(key=lambda x: x["record"])
        for a, b in zip(parts, parts[1:]):
            if a["track"] != b["track"] or a["record"] + a["frames"] != b["record"]:
                return None
        whole = dict(parts[0], frames=sum(p["frames"] for p in parts), end=sum(p["frames"] for p in parts), compound=(info or {}).get("name"), pieces=len(parts),
                     bin=list(st.get("pool_bin") or []))
        for it in items:
            tl["items"][it.n] = None
        tl["items"] = [x for x in tl["items"] if x is not None] + [whole]
        # it clears the timeline's in and out marks
        tl["marks"] = None
        save(st)
        return TimelineItem(self.project, self.name, len(tl["items"]) - 1)


class Project:
    def RefreshLUTList(self):
        return True

    def __init__(self, where):
        self.where = where  # library key, folder path, name

    def _data(self, st):
        return st["projects"][self.where[0]][self.where[1]][self.where[2]]

    def _timeline(self, st, name):
        return [t for t in self._data(st)["timelines"] if t["name"] == name][0]

    def GetName(self):
        return self.where[2]

    def GetSettings(self):
        return dict(self._data(load())["settings"])

    def SetSettings(self, values):
        st = load()
        data = self._data(st)
        if "timelineFrameRate" in values and data["timelines"] and values["timelineFrameRate"] != data["settings"]["timelineFrameRate"]:
            return False
        data["settings"].update(values)
        save(st)
        return True

    def GetTimelineCount(self):
        return len(self._data(load())["timelines"])

    def GetTimelineByIndex(self, n):
        return Timeline(self, self._data(load())["timelines"][n - 1]["name"])

    def SetCurrentTimeline(self, tl):
        st = load()
        self._data(st)["current"] = tl.name
        save(st)
        return True

    def GetMediaPool(self):
        return MediaPool(self)


class ProjectManager:
    def __init__(self):
        self.folder = ""

    def _lib(self, st):
        return key(st["libraries"][st["current"]])

    def _here(self, st):
        return st["projects"].setdefault(self._lib(st), {}).setdefault(self.folder, {})

    def GetCurrentDatabase(self):
        st = load()
        if lost(st):
            return None
        return dict(st["libraries"][st["current"]])

    def GetDatabaseList(self):
        return [dict(x) for x in load()["libraries"]]

    def SetCurrentDatabase(self, info):
        st = load()
        for n, lib in enumerate(st["libraries"]):
            if key(lib) == key(info):
                st["current"], st["open"] = n, None
                save(st)
                self.folder = ""
                call("SetCurrentDatabase", lib["DbName"])
                return True
        return False

    def GetCurrentProject(self):
        st = load()
        return Project(st["open"]) if st.get("open") else None

    def GetCurrentFolder(self):
        return self.folder.split("/")[-1]

    def GotoRootFolder(self):
        self.folder = ""
        return True

    def OpenFolder(self, name):
        st = load()
        want = (self.folder + "/" + name).strip("/")
        if want in st["projects"].get(self._lib(st), {}):
            self.folder = want
            return True
        return False

    def CreateFolder(self, name):
        st = load()
        st["projects"].setdefault(self._lib(st), {}).setdefault((self.folder + "/" + name).strip("/"), {})
        save(st)
        return True

    def GetProjectListInCurrentFolder(self):
        # as the real Resolve 21.1: a project just made is not listed until it is saved
        return sorted(k for k, v in self._here(load()).items() if not v.get("unlisted"))

    def _open(self, st, name):
        st["open"] = [self._lib(st), self.folder, name]
        save(st)
        return Project(st["open"])

    def LoadProject(self, name):
        st = load()
        if name not in self._here(st):
            return None
        call("LoadProject", name)
        return self._open(load(), name)

    def CreateProject(self, name, media=None):
        st = load()
        if name in self._here(st):
            return None
        self._here(st)[name] = dict(new_project(name), unlisted=True)
        save(st)
        call("CreateProject", name)
        return self._open(load(), name)

    def ImportProject(self, path, name=None):
        st = load()
        name = name or os.path.splitext(os.path.basename(path))[0]
        if not os.path.isfile(path) or name in self._here(st):
            return False
        with open(path, encoding="utf-8") as fh:
            self._here(st)[name] = new_project(name, json.load(fh).get("fps", "24"))
        save(st)
        call("ImportProject", path, name)
        return True

    def ExportProject(self, name, path, stills=True):
        st = load()
        if name not in self._here(st):
            return False
        if lost(st):
            # half a file, and no error
            with open(path, "w", encoding="utf-8") as fh:
                fh.write('{"fps": ')
            return True
        with open(path, "w", encoding="utf-8") as fh:
            json.dump({"fps": self._here(st)[name]["settings"]["timelineFrameRate"], "timelines": [t["name"] for t in self._here(st)[name]["timelines"]]}, fh)
        call("ExportProject", name, path)
        return True

    def SaveProject(self):
        st = load()
        if not st.get("open") or lost(st):
            return False
        if Project(st["open"])._data(st).get("untitled"):
            st["save_dialog"] = True
            save(st)
            return False
        Project(st["open"])._data(st)["saved"] += 1
        Project(st["open"])._data(st).pop("unlisted", None)
        save(st)
        return True

    def _cloud(self, settings, make):
        st = load()
        name = settings.get("projectName")
        if not st.get("cloud") or not name or not settings.get("projectMediaPath"):
            return None
        self.folder = ""
        here = self._here(st)
        if make:
            if name in here:
                return None
            here[name] = new_project(name)
            here[name]["cloud"] = {k: v for k, v in settings.items()}
        elif name not in here:
            return None
        save(st)
        call("CreateCloudProject" if make else "LoadCloudProject", name)
        return self._open(load(), name)

    def LoadCloudProject(self, settings):
        return self._cloud(settings, False)

    def CreateCloudProject(self, settings):
        return self._cloud(settings, True)


class Resolve:
    CLOUD_SETTING_PROJECT_NAME = "projectName"
    CLOUD_SETTING_PROJECT_MEDIA_PATH = "projectMediaPath"
    CLOUD_SETTING_IS_COLLAB = "isCollab"
    CLOUD_SETTING_SYNC_MODE = "syncMode"
    CLOUD_SYNC_NONE, CLOUD_SYNC_PROXY_ONLY, CLOUD_SYNC_PROXY_AND_ORIG = 0, 1, 2

    def __init__(self):
        self.pm = ProjectManager()

    def GetProductName(self):
        return "DaVinci Resolve Studio (stand-in)"

    def OpenPage(self, page):
        st = load()
        if st.get("page_stuck"):
            return False
        st["page"] = page
        save(st)
        call("OpenPage", page)
        return True

    def GetCurrentPage(self):
        return load().get("page", "edit")

    def GetVersionString(self):
        return "21.1.0.stand-in"

    def GetProjectManager(self):
        return self.pm


def scriptapp(name):
    if not PATH or not os.path.isfile(PATH) or load().get("not_running"):
        return None
    # Connecting to a real Resolve was seen to leave the process in the plain C locale: a file opened after it with
    # no encoding named is then read and written as ASCII.
    try:
        locale.setlocale(locale.LC_ALL, "C")
    except locale.Error:
        pass
    return Resolve()
