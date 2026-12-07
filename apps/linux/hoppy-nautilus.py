# Hoppy: "Send with Hoppy" at the top level of the Files (Nautilus) right-click menu.
#
# Installed by the .deb as /usr/share/nautilus-python/extensions/hoppy.py; loaded by
# nautilus-python (package python3-nautilus) in Nautilus 3.x (Ubuntu 22.04: API 3.0,
# get_file_items(window, files)) and 43+ (API 4.0, get_file_items(files)). With it active,
# the tray does not write the "Scripts" entry (crates/hoppy-cli/src/linux/integration.rs).
#
# Runs /usr/bin/hoppyw send -- FILE... with an argv list (no shell), only for local regular
# files; folders and remote locations (sftp://, smb://, trash) get no entry.
# Written by Hoppy; part of the hoppy package.

import os
import subprocess

import gi

try:
    gi.require_version("Nautilus", "4.0")
except ValueError:
    gi.require_version("Nautilus", "3.0")

from gi.repository import GObject, Nautilus  # noqa: E402

HOPPYW = "/usr/bin/hoppyw"
# hoppy_core::protocol::MAX_FILES: hoppyw refuses more.
MAX_FILES = 10_000


def _italian():
    """Italian when the message locale is (gettext order, as in hoppyw: linux/mod.rs)."""
    env = {k: os.environ.get(k, "") for k in ("LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG")}
    messages = env["LC_ALL"] or env["LC_MESSAGES"] or env["LANG"]
    c_locale = not messages or messages in ("C", "POSIX") or messages.startswith("C.")
    if not c_locale:
        first = next((p for p in env["LANGUAGE"].split(":") if p), "")
        if first:
            return first.startswith("it")
    return messages.startswith("it")


if _italian():
    LABEL, TIP = "Invia con Hoppy", "Invia i file selezionati a un dispositivo vicino"
else:
    LABEL, TIP = "Send with Hoppy", "Send the selected files to a nearby device"

_children = []


def _local_paths(files):
    """Absolute paths of the selection, or None if anything is not a local regular file."""
    paths = []
    for f in files:
        if f.get_uri_scheme() != "file" or f.is_directory():
            return None
        location = f.get_location()
        path = location.get_path() if location is not None else None
        if not path or not os.path.isfile(path):
            return None
        paths.append(path)
    return paths if 0 < len(paths) <= MAX_FILES else None


def _send(_item, paths):
    # Reap the ones that ended (no zombies in Nautilus).
    _children[:] = [c for c in _children if c.poll() is None]
    try:
        child = subprocess.Popen(
            [HOPPYW, "send", "--", *paths],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            close_fds=True,
            start_new_session=True,
        )
        _children.append(child)
    except OSError:
        pass


class HoppyMenu(GObject.GObject, Nautilus.MenuProvider):
    def get_file_items(self, *args):
        # 3.x: (window, files); 4.x: (files).
        files = args[-1]
        if not os.access(HOPPYW, os.X_OK):
            return []
        paths = _local_paths(files)
        if paths is None:
            return []
        item = Nautilus.MenuItem(name="Hoppy::send", label=LABEL, tip=TIP, icon="hoppy")
        item.connect("activate", _send, paths)
        return [item]

    def get_background_items(self, *args):
        return []
