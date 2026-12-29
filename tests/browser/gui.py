#!/usr/bin/env python3
"""Drives the page of `phonehop gui` in a real browser, through WebDriver.

Usage: gui.py PHONEHOP chrome|firefox   (PHONEHOP built with --features fake)
It needs chromedriver or geckodriver: on PATH, or in the folder that CHROMEWEBDRIVER or
GECKOWEBDRIVER names, as on GitHub's runners. Only a fake phone and a made-up iPhone are used.
"""
import contextlib
import datetime
import json
import os
import pathlib
import plistlib
import shutil
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request

ELEMENT = "element-6066-11e4-a52e-4f735466cecf"  # the name that the WebDriver standard gives it
ENTER = "\ue007"
ARABIC = "\u0635\u0648\u0631"  # "pictures"
# The width of a small phone, in CSS pixels: the page works from there on.
NARROW = 320
BROWSERS = {
    "chrome": ("chromedriver", "CHROMEWEBDRIVER", {
        "browserName": "chrome",
        "goog:chromeOptions": {"args": ["--headless=new", "--no-sandbox"]},
    }),
    "firefox": ("geckodriver", "GECKOWEBDRIVER", {
        "browserName": "firefox",
        "moz:firefoxOptions": {"args": ["-headless"]},
    }),
}


class Browser:
    def __init__(self, port, capabilities):
        self.base = f"http://127.0.0.1:{port}"
        self.path = ""
        wanted = {"capabilities": {"alwaysMatch": capabilities}}
        until = time.monotonic() + 30
        while True:
            try:
                self.path = "/session/" + self.call("POST", "/session", wanted)["sessionId"]
                return
            except (ConnectionError, urllib.error.URLError):
                if time.monotonic() > until:
                    raise
                time.sleep(0.2)

    def call(self, method, path, body=None):
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(self.base + self.path + path, data, method=method)
        request.add_header("Content-Type", "application/json")
        try:
            with urllib.request.urlopen(request, timeout=60) as answer:
                return json.load(answer)["value"]
        except urllib.error.HTTPError as e:
            raise RuntimeError(f"{method} {path}: {e.read().decode()}") from None

    def run(self, script):
        return self.call("POST", "/execute/sync", {"script": script, "args": []})

    def find(self, element_id):
        found = self.call("POST", "/element", {"using": "css selector", "value": f"#{element_id}"})
        return "/element/" + found[ELEMENT]

    def click(self, element_id):
        self.call("POST", self.find(element_id) + "/click", {})

    def type(self, element_id, text):
        self.call("POST", self.find(element_id) + "/value", {"text": text})

    def wait(self, script, what):
        until = time.monotonic() + 60
        while not self.run(f"return Boolean({script})"):
            if time.monotonic() > until:
                raise SystemExit(f"FAIL: {what}\n{self.run('return document.body.innerText')}")
            time.sleep(0.1)

    def wait_title(self, begins):
        text = "document.getElementById('title')?.textContent"
        self.wait(f"{text}?.startsWith({json.dumps(begins)})", f"no title {begins!r}")

    def settle(self):
        """A press that stays on its screen has no title to wait for: give its answer time."""
        time.sleep(0.5)

    def go(self, url):
        """A new page, also when only the part after `#` differs."""
        self.call("POST", "/url", {"url": "about:blank"})
        self.call("POST", "/url", {"url": url})

    def narrow(self, name):
        """The page as narrow as a small phone. A window of Chrome or Firefox is at least 500
        pixels wide. Chrome narrows the page inside it, through a command of its own driver;
        Firefox has none, so its page is as narrow as its window."""
        if name == "chrome":
            metrics = {"width": NARROW, "height": 640, "deviceScaleFactor": 1, "mobile": False}
            self.call("POST", "/goog/cdp/execute",
                      {"cmd": "Emulation.setDeviceMetricsOverride", "params": metrics})
        else:
            self.call("POST", "/window/rect", {"width": NARROW, "height": 640})
        return self.run("return window.innerWidth")


def check(ok, what):
    if not ok:
        raise SystemExit(f"FAIL: {what}")
    print(f"ok: {what}")


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def iphone(folder):
    """The backup of an iPhone, as Finder makes one, whose only photo is in the Hidden album."""
    library = folder.with_suffix(".sqlite")
    with contextlib.closing(sqlite3.connect(library)) as db:
        db.execute("CREATE TABLE ZASSET (ZDIRECTORY, ZFILENAME, ZHIDDEN)")
        db.execute("INSERT INTO ZASSET VALUES ('DCIM/100APPLE', 'IMG_0001.JPG', 1)")
        db.commit()
    files = {"Media/PhotoData/Photos.sqlite": library.read_bytes(),
             "Media/DCIM/100APPLE/IMG_0001.JPG": b"a photo"}
    folder.mkdir()
    with contextlib.closing(sqlite3.connect(folder / "Manifest.db")) as db:
        db.execute("CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT,"
                   " flags INTEGER, file BLOB)")
        for i, (path, content) in enumerate(files.items()):
            name = f"{i:040x}"
            about = {"$archiver": "NSKeyedArchiver", "$top": {"root": plistlib.UID(1)},
                     "$objects": ["$null", {"LastModified": 1_700_000_000, "Size": len(content)}]}
            about = plistlib.dumps(about, fmt=plistlib.FMT_BINARY)
            row = (name, "CameraRollDomain", path, 1, about)
            db.execute("INSERT INTO Files VALUES (?, ?, ?, ?, ?)", row)
            (folder / name[:2]).mkdir(exist_ok=True)
            (folder / name[:2] / name).write_bytes(content)
        db.commit()
    lists = {
        "Manifest": {"IsEncrypted": False, "Lockdown": {"ProductVersion": "18.5"}},
        "Status": {"SnapshotState": "finished"},
        "Info": {"Product Name": "iPhone 8", "Last Backup Date": datetime.datetime(2026, 12, 29)},
    }
    for name, content in lists.items():
        (folder / f"{name}.plist").write_bytes(plistlib.dumps(content))


def hidden_photos(b, work):
    """An iPhone whose photos are all hidden: they are left out, and the page can choose them."""
    folder = work / "iphone"
    iphone(folder)
    b.click("back")
    b.wait("document.getElementById('begin-export')", "no way back to Home")
    b.click("begin-export")
    b.wait("document.getElementById('path')", "no field for a folder")
    b.type("path", str(folder) + ENTER)
    b.wait_title("Export: ")
    row = "document.querySelector('[data-act=row][data-id=photos]')"
    check(b.run(f"return {row} && !{row}.disabled && !{row}.checked"),
          "photos that are all hidden can be chosen, and are not at first")
    b.type("more", " ")
    option = "document.querySelector('[data-id=hidden_photos]')"
    b.wait(option, "no choice for the Hidden album")
    b.type(b.run(f"return {option}.id"), " ")
    b.wait(f"{option}.checked && {row}.checked", "the choice does not tick the photos")
    check(True, "the choice for the Hidden album ticks the photos")
    b.type(b.run(f"return {row}.id"), " ")
    b.wait(f"!{option}.checked && !{row}.checked", "the photos do not untick the choice")
    b.type(b.run(f"return {row}.id"), " ")
    b.wait(f"{option}.checked && {row}.checked", "the photos do not tick the choice")
    job(b)
    photo = "*_export/Photos/Pictures/iPhone hidden/100APPLE/*/IMG_0001.JPG"
    check([p.read_bytes() for p in work.glob(photo)] == [b"a photo"], "the hidden photo is there")


def job(b, password=None):
    """From Choose to Done."""
    b.click("next")
    if password:
        b.wait("document.getElementById('repeat')", "no field for a password")
        b.type("password", password)
        b.type("repeat", password + ENTER)
    b.wait("document.getElementById('start')", "no Confirm")
    check(b.run("return document.activeElement.id") == "title", "the focus is on the new title")
    # Start counts 1.2 s after Confirm appeared, as Enter does in the terminal UI.
    time.sleep(1.4)
    b.click("start")
    b.wait_title("Done")


def drive(b, name, link, work):
    b.go(link)
    b.wait("document.getElementById('begin-backup')", "Home does not appear")
    check("#" not in b.call("GET", "/url"), "the code is out of the address")
    check(b.run("return document.cookie") == "", "there is no cookie")
    b.call("POST", "/refresh", {})
    b.wait("document.getElementById('begin-backup')", "a reload loses the page")

    b.click("begin-backup")
    b.wait_title("Back up: ")
    # With the keyboard: a click does not give a box the focus on every system.
    b.type("more", " ")
    b.wait("document.getElementById('excludes')", "no more choices")
    check(b.run("return document.activeElement.id") == "more", "the focus stays where it was")
    # The label of each folder, and where its pieces are drawn, from left to right.
    folders = b.run("""return [...document.querySelectorAll("[data-act=dir]")].map((box) => {
        const label = box.parentElement.querySelector("label");
        const left = (element) => element.getBoundingClientRect().left;
        const parts = [...label.querySelectorAll("bdi, .note")];
        return [label.innerText, parts.map((part) => part.innerText), parts.map(left)];
    });""")
    turned = [f for f in folders if f[0].startswith("photo<U+202E>gpj.exe ")]
    check(len(turned) == 1, "a mark that turns a name around is shown")
    check(any(f[0].startswith("two  spaces ") for f in folders), "two spaces are two")
    arabic = [f for f in folders if f[0].startswith(ARABIC)]
    check(len(arabic) == 1 and arabic[0][1][0] == ARABIC, "an Arabic name stays as it is")
    check(arabic[0][2] == sorted(arabic[0][2]), "it does not turn the size behind it around")
    b.type("excludes", "*.iso")
    b.click("row-0")
    b.settle()
    b.wait("!document.getElementById('row-0').checked", "a row is not unticked")
    b.click("row-0")
    b.settle()
    b.wait("document.getElementById('row-0').checked", "a row is not ticked")
    value = b.run("return document.getElementById('excludes').value")
    check(value == "*.iso", "typed text survives another press")
    # The browser changes a box at once. When phonehop does not hear of it, or refuses it, the
    # page asks for the screen again: it shows what phonehop has, and Start does that.
    lost = """const real = window.fetch;
        window.fetch = () => {
            window.fetch = real;
            return Promise.reject(new TypeError("lost"));
        };"""
    refused = "row.dataset.id = 'nothing';"
    for what, spoil in [("gets lost", lost), ("is refused", refused)]:
        b.run(f"const row = document.getElementById('row-0'); row.dataset.old = '1'; {spoil}")
        b.click("row-0")
        b.wait("(row => row && !row.dataset.old && row.checked)(document.getElementById('row-0'))",
               f"the page keeps a choice whose press {what}")
        check(True, f"the box goes back when its press {what}")
    # Two clicks at once: the answer to the first one changes the screen before the second one is
    # sent. That one was not made on the new screen, and must not say so: it could be Start.
    b.run("""const real = window.fetch, row = document.getElementById("row-0");
        window.sent = [];
        window.fetch = (path, request) => {
            window.sent.push(JSON.parse(request.body).seen);
            return real(path, request);
        };
        row.click();
        row.click();""")
    b.wait("window.sent.length >= 2", "two clicks are not two presses")
    first, second = b.run("return window.sent")[:2]
    check(second <= first, "a press does not name a screen that came after its click")
    b.wait("document.getElementById('row-0').checked", "two clicks do not end where they began")
    width = b.narrow(name)
    if name == "chrome":
        check(width == NARROW, f"the page is {NARROW} pixels wide")
    fits = "document.documentElement.scrollWidth <= document.documentElement.clientWidth"
    check(b.run(f"return {fits}"), f"nothing is wider than the page ({width} pixels)")
    job(b, "pw-from-the-page")
    backups = [p for p in work.iterdir() if (p / "header.json").is_file()]
    check(len(backups) == 1, "a backup is there")

    b.click("back")
    b.wait("document.getElementById('begin-export')", "no way back to Home")
    b.click("begin-export")
    b.wait("document.getElementById('path')", "no field for a folder")
    b.type("path", str(backups[0]) + ENTER)
    b.wait_title("Password of this backup")
    b.type("password", "pw-from-the-page" + ENTER)
    b.wait_title("Export: ")
    job(b)
    export = work / (backups[0].name + "_export")
    check((export / "README.txt").is_file(), "an export is there")
    hidden_photos(b, work)

    # A tab without a code, and one with a wrong code: neither gets in.
    page = link.split("#")[0]
    b.run("sessionStorage.clear()")
    b.go(page)
    b.wait_title("This page is closed")
    b.go(page + "#" + "0" * 64)
    b.wait_title("This page is closed")
    # The terminal's link opens the page again, where it was.
    b.go(link)
    b.wait_title("Done")
    b.click("quit")
    b.wait_title("phonehop has ended")


def main():
    phonehop, name = os.path.abspath(sys.argv[1]), sys.argv[2]
    program, folder, capabilities = BROWSERS[name]
    path = os.pathsep.join(filter(None, [os.environ.get(folder), os.environ["PATH"]]))
    driver_path = shutil.which(program, path=path)
    if not driver_path:
        raise SystemExit(f"{program} is missing")
    with tempfile.TemporaryDirectory() as tmp:
        tmp = pathlib.Path(tmp).resolve()
        work = tmp / "work"
        work.mkdir()
        (tmp / "phone/DCIM/Camera").mkdir(parents=True)
        (tmp / "phone/DCIM/Camera/a.jpg").write_bytes(os.urandom(200_000))
        for folder in (ARABIC, "photo\u202egpj.exe", "two  spaces"):
            (tmp / "phone" / folder).mkdir()
            (tmp / "phone" / folder / "b.txt").write_bytes(b"b" * 3000)
        env = dict(os.environ, PHONEHOP_STATE_DIR=str(tmp / "state"),
                   PHONEHOP_FAKE_DEVICE=str(tmp / "phone"), PHONEHOP_TEST_WORK_FACTOR="1")
        env.pop("PHONEHOP_PASSWORD", None)
        port = free_port()
        driver = subprocess.Popen([driver_path, f"--port={port}"], stdout=subprocess.DEVNULL)
        gui = subprocess.Popen([phonehop, "gui", "--no-browser"], cwd=work, env=env,
                               stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, text=True)
        try:
            link = gui.stdout.readline().strip()
            check(link.startswith("http://127.0.0.1:"), "phonehop prints a link")
            browser = Browser(port, capabilities)
            try:
                drive(browser, name, link, work)
            finally:
                browser.call("DELETE", "")
            check(gui.wait(timeout=20) == 0, "phonehop has ended")
        finally:
            for process in (gui, driver):
                if process.poll() is None:
                    process.kill()
                process.wait()


main()
