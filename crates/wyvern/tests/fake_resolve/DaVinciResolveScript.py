"""A stand-in for DaVinci Resolve's scripting module, for testing Wyvern's link.

It answers the calls the link makes the way Resolve's documentation says Resolve does,
and keeps everything in one JSON file (WYVERN_FAKE_RESOLVE) so a test can start it in
a known state and read back what was built. It is not Resolve: it proves the link asks
for the right things in the right order, not that Resolve does them.

State file:
  {"libraries": [{"DbType","DbName","IpAddress"?}], "current": 0, "cloud": false,
   "end_frame_counts": false,          # true: endFrame is the last frame used, not the one after
   "projects": {"<library key>": {"<folder path>": {"<name>": project}}},
   "open": [library key, folder path, name] or null, "calls": [...]}
"""
import json
import os

PATH = os.environ.get("WYVERN_FAKE_RESOLVE", "")


def load():
    with open(PATH) as fh:
        return json.load(fh)


def save(st):
    with open(PATH, "w") as fh:
        json.dump(st, fh, indent=1)


def call(name, *args):
    st = load()
    st.setdefault("calls", []).append([name] + [a for a in args if isinstance(a, (str, int, float, bool))])
    save(st)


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
            return ""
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
                                  "tracks": {"video": [{"name": "Video 1", "enabled": True}], "audio": [{"name": "Audio 1", "enabled": True, "kind": "stereo"}]}, "items": [], "markers": []})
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
                frames = min(frames, int(st.get("still_frames", 125)))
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
        self._tl(st)["tracks"][kind][index - 1]["enabled"] = bool(on)
        save(st)
        return True

    def AddMarker(self, frame, colour, name, note, duration, custom=None):
        st = load()
        tl = self._tl(st)
        if any(m["frame"] == frame for m in tl["markers"]) or colour not in ("Blue", "Cyan", "Green", "Yellow", "Red", "Pink", "Purple", "Fuchsia", "Rose", "Lavender", "Sky", "Mint", "Lemon", "Sand", "Cocoa", "Cream"):
            return False
        tl["markers"].append({"frame": frame, "colour": colour, "name": name, "note": note, "frames": duration})
        save(st)
        return True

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
        whole = dict(parts[0], frames=sum(p["frames"] for p in parts), end=sum(p["frames"] for p in parts), compound=(info or {}).get("name"), pieces=len(parts))
        for it in items:
            tl["items"][it.n] = None
        tl["items"] = [x for x in tl["items"] if x is not None] + [whole]
        save(st)
        return TimelineItem(self.project, self.name, len(tl["items"]) - 1)


class Project:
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
        return sorted(self._here(load()).keys())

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
        self._here(st)[name] = new_project(name)
        save(st)
        call("CreateProject", name)
        return self._open(load(), name)

    def ImportProject(self, path, name=None):
        st = load()
        name = name or os.path.splitext(os.path.basename(path))[0]
        if not os.path.isfile(path) or name in self._here(st):
            return False
        with open(path) as fh:
            self._here(st)[name] = new_project(name, json.load(fh).get("fps", "24"))
        save(st)
        call("ImportProject", path, name)
        return True

    def ExportProject(self, name, path, stills=True):
        st = load()
        if name not in self._here(st):
            return False
        with open(path, "w") as fh:
            json.dump({"fps": self._here(st)[name]["settings"]["timelineFrameRate"], "timelines": [t["name"] for t in self._here(st)[name]["timelines"]]}, fh)
        call("ExportProject", name, path)
        return True

    def SaveProject(self):
        st = load()
        if not st.get("open"):
            return False
        Project(st["open"])._data(st)["saved"] += 1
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

    def GetVersionString(self):
        return "21.1.0.stand-in"

    def GetProjectManager(self):
        return self.pm


def scriptapp(name):
    if not PATH or not os.path.isfile(PATH) or load().get("not_running"):
        return None
    return Resolve()
