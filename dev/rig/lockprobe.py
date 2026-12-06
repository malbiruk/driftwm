#!/usr/bin/env python3
"""A stand-in for a game that captures the mouse, run inside the rig guest.

    lockprobe.py sdl  [common] [--fullscreen] [--start-fullscreen] [--mode WxH]
                               [--no-xi2]
    lockprobe.py xlib [common] [--confine] [--blank-cursor] [--no-xfixes]
                               [--churn N] [--fullscreen] [--no-warp]
    lockprobe.py raw  [common]

common: --log PATH --app-id ID [--size WxH] [--arm-file PATH] [--seconds S]

`sdl` is an SDL3 client (ctypes over libSDL3.so.0) in relative mouse mode,
on whichever video driver SDL_VIDEO_DRIVER names. --fullscreen goes
borderless fullscreen once armed, --start-fullscreen creates the window
fullscreen, --mode WxH exclusive fullscreen in the closest display mode,
--no-xi2 turns SDL's XInput2 off so relative mode falls back to warping.

`xlib` is the older way to read a mouse, straight through Xlib: grab the
pointer, hide the cursor, read each motion's offset from the window centre
and warp back to it. --confine grabs with confine_to the window, --no-warp
leaves the cursor shown and only reads motion (with --confine, a confined
cursor), --blank-cursor hides it with an empty cursor image as well as
XFixes, --no-xfixes with the image only. --churn N releases the grab and
shows the cursor after every N motions, then takes both back on the next
frame, so the server's lock is destroyed and created again and again.
--fullscreen asks the window manager for fullscreen once armed.

`raw` only listens, the way an XInput2 client reads a mouse: it maps a plain
window and logs every raw motion the X server sends for a master pointer,
with the slave device it came from and whether that device's x and y are
absolute. The X server's device list goes to the log once, at the start.
It ignores --arm-file and logs from the start.

`xlib`, and `sdl`'s --fullscreen, --start-fullscreen, --mode and --no-xi2,
are for triage by hand: no scenario uses them.

Nothing is captured until --arm-file exists (if given), so the pointer can
be put over the window first. Every line of --log is one JSON record with
`t` (CLOCK_MONOTONIC seconds) and `ev`; a motion carries its position, its
delta and where it can tell its source. The probe draws every frame, since
a window that never draws may never be shown.
"""

import argparse
import ctypes
import json
import os
import signal
import sys
import time


class Log:
    def __init__(self, path):
        self.out = open(path, "w", buffering=1)

    def __call__(self, ev, **fields):
        self.out.write(json.dumps({"t": round(time.monotonic(), 6), "ev": ev, **fields}) + "\n")


def size_arg(text):
    w, h = text.lower().split("x")
    return int(w), int(h)


class Clock:
    def __init__(self, seconds, arm_file):
        self.end = time.monotonic() + seconds
        self.arm_file = arm_file
        self.stopped = False
        signal.signal(signal.SIGTERM, self.stop)
        signal.signal(signal.SIGINT, self.stop)

    def stop(self, *_):
        self.stopped = True

    def running(self):
        return not self.stopped and time.monotonic() < self.end

    def armed(self):
        return self.arm_file is None or os.path.exists(self.arm_file)


SDL_INIT_VIDEO = 0x20
SDL_WINDOW_FULLSCREEN = 0x1
SDL_WINDOW_RESIZABLE = 0x20
FLAG_NAMES = {0x1: "fullscreen", 0x100: "mouse_grabbed", 0x200: "input_focus",
              0x400: "mouse_focus", 0x4000: "mouse_capture", 0x8000: "relative"}
SDL_EVENT_QUIT = 0x100
SDL_EVENT_MOUSE_MOTION = 0x400
SDL_EVENT_MOUSE_BUTTON_DOWN = 0x401
SDL_EVENT_MOUSE_BUTTON_UP = 0x402
WINDOW_EVENTS = {
    0x202: "shown", 0x203: "hidden", 0x205: "moved", 0x206: "resized",
    0x207: "pixel_size_changed", 0x20C: "mouse_enter", 0x20D: "mouse_leave",
    0x20E: "focus_gained", 0x20F: "focus_lost", 0x213: "display_changed",
    0x216: "occluded", 0x217: "enter_fullscreen", 0x218: "leave_fullscreen",
}


class SdlEvent(ctypes.Union):
    _fields_ = [("type", ctypes.c_uint32), ("raw", ctypes.c_uint8 * 128)]


def load_sdl():
    sdl = ctypes.CDLL("libSDL3.so.0")
    p, i32, u32, u64, b, f = (ctypes.c_void_p, ctypes.c_int, ctypes.c_uint32, ctypes.c_uint64,
                              ctypes.c_bool, ctypes.c_float)
    for name, res, args in (
        ("SDL_Init", b, [u32]), ("SDL_GetError", ctypes.c_char_p, []),
        ("SDL_SetHint", b, [ctypes.c_char_p, ctypes.c_char_p]),
        ("SDL_GetVersion", i32, []), ("SDL_GetCurrentVideoDriver", ctypes.c_char_p, []),
        ("SDL_CreateWindow", p, [ctypes.c_char_p, i32, i32, u64]),
        ("SDL_CreateRenderer", p, [p, ctypes.c_char_p]),
        ("SDL_SetRenderDrawColor", b, [p, ctypes.c_uint8, ctypes.c_uint8, ctypes.c_uint8,
                                       ctypes.c_uint8]),
        ("SDL_RenderClear", b, [p]), ("SDL_RenderPresent", b, [p]),
        ("SDL_SetWindowRelativeMouseMode", b, [p, b]),
        ("SDL_GetWindowFlags", u64, [p]), ("SDL_GetKeyboardFocus", p, []),
        ("SDL_GetWindowSize", b, [p, ctypes.POINTER(i32), ctypes.POINTER(i32)]),
        ("SDL_GetWindowSizeInPixels", b, [p, ctypes.POINTER(i32), ctypes.POINTER(i32)]),
        ("SDL_GetGlobalMouseState", u32, [ctypes.POINTER(f), ctypes.POINTER(f)]),
        ("SDL_GetPrimaryDisplay", u32, []),
        ("SDL_GetClosestFullscreenDisplayMode", b, [u32, i32, i32, f, b, p]),
        ("SDL_SetWindowFullscreenMode", b, [p, p]),
        ("SDL_SetWindowFullscreen", b, [p, b]),
        ("SDL_PollEvent", b, [ctypes.POINTER(SdlEvent)]),
        ("SDL_Quit", None, []),
    ):
        fn = getattr(sdl, name)
        fn.restype, fn.argtypes = res, args
    return sdl


def run_sdl(args, log, clock):
    if args.no_xi2:
        os.environ["SDL_VIDEO_X11_XINPUT2"] = "0"
    os.environ["SDL_APP_ID"] = args.app_id
    sdl = load_sdl()
    if not sdl.SDL_Init(SDL_INIT_VIDEO):
        raise SystemExit(f"SDL_Init: {sdl.SDL_GetError().decode()}")
    w, h = args.size
    flags = SDL_WINDOW_RESIZABLE | (SDL_WINDOW_FULLSCREEN if args.start_fullscreen else 0)
    win = sdl.SDL_CreateWindow(args.app_id.encode(), w, h, flags)
    if not win:
        raise SystemExit(f"window: {sdl.SDL_GetError().decode()}")
    ren = sdl.SDL_CreateRenderer(win, b"software")
    if not ren:
        raise SystemExit(f"renderer: {sdl.SDL_GetError().decode()}")
    v = sdl.SDL_GetVersion()
    log("start", kind="sdl", driver=sdl.SDL_GetCurrentVideoDriver().decode(),
        sdl_version=f"{v // 1000000}.{v // 1000 % 1000}.{v % 1000}", pid=os.getpid(),
        xi2=not args.no_xi2, display=os.environ.get("DISPLAY"),
        wayland=os.environ.get("WAYLAND_DISPLAY"))

    def window_size():
        ww, wh, pw, ph = (ctypes.c_int() for _ in range(4))
        sdl.SDL_GetWindowSize(win, ctypes.byref(ww), ctypes.byref(wh))
        sdl.SDL_GetWindowSizeInPixels(win, ctypes.byref(pw), ctypes.byref(ph))
        return [ww.value, wh.value], [pw.value, ph.value]

    armed = False
    flags_seen = None
    event = SdlEvent()
    frame = 0
    gx, gy = ctypes.c_float(), ctypes.c_float()
    while clock.running():
        if not armed and clock.armed():
            armed = True
            if args.mode:
                mode = (ctypes.c_uint8 * 64)()
                display = sdl.SDL_GetPrimaryDisplay()
                found = sdl.SDL_GetClosestFullscreenDisplayMode(display, *args.mode, 0.0, False,
                                                               mode)
                mw, mh = ctypes.cast(mode, ctypes.POINTER(ctypes.c_int))[2:4]
                ok = found and sdl.SDL_SetWindowFullscreenMode(win, mode)
                ok = ok and sdl.SDL_SetWindowFullscreen(win, True)
                log("fullscreen_mode", asked=list(args.mode), mode=[mw, mh], ok=bool(ok),
                    error=None if ok else sdl.SDL_GetError().decode())
            elif args.fullscreen:
                ok = sdl.SDL_SetWindowFullscreenMode(win, None) and \
                    sdl.SDL_SetWindowFullscreen(win, True)
                log("fullscreen", ok=bool(ok))
            ok = sdl.SDL_SetWindowRelativeMouseMode(win, True)
            log("armed", relative=bool(ok), error=None if ok else sdl.SDL_GetError().decode())
        while sdl.SDL_PollEvent(ctypes.byref(event)):
            raw = bytes(event.raw)
            kind = event.type
            if kind == SDL_EVENT_MOUSE_MOTION:
                which = ctypes.c_uint32.from_buffer_copy(raw, 20).value
                x, y, dx, dy = (ctypes.c_float.from_buffer_copy(raw, o).value
                                for o in (28, 32, 36, 40))
                log("motion", which=which, x=round(x, 3), y=round(y, 3), dx=round(dx, 3),
                    dy=round(dy, 3), sdl_ns=ctypes.c_uint64.from_buffer_copy(raw, 8).value)
            elif kind in (SDL_EVENT_MOUSE_BUTTON_DOWN, SDL_EVENT_MOUSE_BUTTON_UP):
                log("button", button=raw[24], down=kind == SDL_EVENT_MOUSE_BUTTON_DOWN)
            elif kind in WINDOW_EVENTS:
                d1 = ctypes.c_int32.from_buffer_copy(raw, 20).value
                d2 = ctypes.c_int32.from_buffer_copy(raw, 24).value
                log("window", what=WINDOW_EVENTS[kind], data=[d1, d2])
            elif kind == SDL_EVENT_QUIT:
                clock.stop()
        flags = sdl.SDL_GetWindowFlags(win)
        state = (sorted(n for bit, n in FLAG_NAMES.items() if flags & bit),
                 sdl.SDL_GetKeyboardFocus() == win, *window_size())
        if state != flags_seen:
            flags_seen = state
            log("flags", flags=state[0], keyboard_focus=state[1], size=state[2], pixels=state[3])
        if frame % 15 == 0:
            sdl.SDL_GetGlobalMouseState(ctypes.byref(gx), ctypes.byref(gy))
            log("global", x=round(gx.value, 3), y=round(gy.value, 3))
        shade = 64 + frame % 64
        sdl.SDL_SetRenderDrawColor(ren, shade, 96, 160 if armed else 64, 255)
        sdl.SDL_RenderClear(ren)
        sdl.SDL_RenderPresent(ren)
        frame += 1
        time.sleep(0.004)
    log("stop")
    sdl.SDL_Quit()


def run_xlib(args, log, clock):
    from Xlib import X, display as xdisplay

    d = xdisplay.Display()
    screen = d.screen()
    w, h = args.size
    win = screen.root.create_window(
        100, 100, w, h, 0, screen.root_depth, X.InputOutput, X.CopyFromParent,
        background_pixel=screen.white_pixel,
        event_mask=(X.ExposureMask | X.StructureNotifyMask | X.PointerMotionMask
                    | X.ButtonPressMask | X.ButtonReleaseMask | X.KeyPressMask
                    | X.KeyReleaseMask | X.EnterWindowMask | X.LeaveWindowMask
                    | X.FocusChangeMask))
    win.set_wm_class(args.app_id, args.app_id)
    win.set_wm_name(args.app_id)
    gc = win.create_gc(foreground=screen.black_pixel)
    xfixes = not args.no_xfixes and d.has_extension("XFIXES")
    if xfixes:
        d.xfixes_query_version()
    blank = None
    if args.blank_cursor or args.no_xfixes:
        pixmap = win.create_pixmap(1, 1, 1)
        blank = pixmap.create_cursor(pixmap, (0, 0, 0), (0, 0, 0), 0, 0)
    win.map()
    d.sync()
    log("start", kind="xlib", pid=os.getpid(), display=os.environ.get("DISPLAY"),
        xfixes=xfixes, blank_cursor=blank is not None, confine=args.confine,
        warp=not args.no_warp, churn=args.churn, root=[screen.width_in_pixels,
                                                     screen.height_in_pixels])

    geometry = [0, 0, w, h]
    mapped = False
    armed = False
    captured = False
    motions = 0
    frame = 0
    pending_recapture = False

    def centre():
        return geometry[2] // 2, geometry[3] // 2

    def capture():
        mask = X.PointerMotionMask | X.ButtonPressMask | X.ButtonReleaseMask
        status = win.grab_pointer(False, mask, X.GrabModeAsync, X.GrabModeAsync,
                                  win if args.confine else X.NONE,
                                  blank if (blank and not args.no_warp) else X.NONE,
                                  X.CurrentTime)
        hidden = False
        if not args.no_warp:
            if xfixes:
                win.xfixes_hide_cursor()
                hidden = True
            if blank:
                win.change_attributes(cursor=blank)
                hidden = True
        if not args.no_warp:
            win.warp_pointer(*centre())
        d.flush()
        log("capture", grab_status=status, hidden=hidden, centre=list(centre()))
        return status == X.GrabSuccess

    def release():
        d.ungrab_pointer(X.CurrentTime)
        if not args.no_warp:
            if xfixes:
                win.xfixes_show_cursor()
            if blank:
                win.change_attributes(cursor=X.NONE)
        d.flush()
        log("release")

    def fullscreen():
        state = d.intern_atom("_NET_WM_STATE")
        full = d.intern_atom("_NET_WM_STATE_FULLSCREEN")
        from Xlib.protocol import event as xevent
        message = xevent.ClientMessage(window=win, client_type=state,
                                       data=(32, [1, full, 0, 1, 0]))
        screen.root.send_event(message, event_mask=X.SubstructureRedirectMask
                               | X.SubstructureNotifyMask)
        d.flush()
        log("fullscreen_request")

    while clock.running():
        if mapped and not armed and clock.armed():
            armed = True
            if args.fullscreen:
                fullscreen()
            captured = capture()
        if pending_recapture:
            pending_recapture = False
            captured = capture()
        while d.pending_events():
            e = d.next_event()
            if e.type == X.MotionNotify:
                cx, cy = centre()
                dx, dy = e.event_x - cx, e.event_y - cy
                record = dict(x=e.event_x, y=e.event_y, root=[e.root_x, e.root_y],
                              same_screen=e.same_screen, xtime=e.time)
                if captured and not args.no_warp:
                    if dx == 0 and dy == 0:
                        log("motion_at_centre", **record)
                        continue
                    log("motion", dx=dx, dy=dy, **record)
                    win.warp_pointer(cx, cy)
                    d.flush()
                else:
                    log("motion", **record)
                motions += 1
                if args.churn and captured and motions % args.churn == 0:
                    release()
                    captured = False
                    pending_recapture = True
            elif e.type in (X.EnterNotify, X.LeaveNotify):
                log("enter" if e.type == X.EnterNotify else "leave", mode=e.mode,
                    detail=e.detail, x=e.event_x, y=e.event_y)
            elif e.type in (X.FocusIn, X.FocusOut):
                log("focus_in" if e.type == X.FocusIn else "focus_out", mode=e.mode,
                    detail=e.detail)
            elif e.type in (X.ButtonPress, X.ButtonRelease):
                log("button", button=e.detail, down=e.type == X.ButtonPress)
            elif e.type in (X.KeyPress, X.KeyRelease):
                log("key", code=e.detail, down=e.type == X.KeyPress)
            elif e.type == X.ConfigureNotify:
                geometry[:] = [e.x, e.y, e.width, e.height]
                log("configure", geometry=list(geometry))
            elif e.type == X.MapNotify:
                mapped = True
                log("mapped")
            elif e.type == X.UnmapNotify:
                log("unmapped")
        shade = 64 + frame % 128
        gc.change(foreground=(shade << 16) | (96 << 8) | (200 if armed else 64))
        win.fill_rectangle(gc, 0, 0, geometry[2], geometry[3])
        d.flush()
        if frame % 15 == 0:
            p = win.query_pointer()
            log("pointer", x=p.win_x, y=p.win_y, root=[p.root_x, p.root_y])
        frame += 1
        time.sleep(0.004)
    log("stop")


def run_raw(args, log, clock):
    import struct

    from Xlib import X, display as xdisplay
    from Xlib.ext import ge, xinput

    d = xdisplay.Display()
    screen = d.screen()
    w, h = args.size
    win = screen.root.create_window(100, 100, w, h, 0, screen.root_depth, X.InputOutput,
                                    X.CopyFromParent, background_pixel=screen.white_pixel)
    win.set_wm_class(args.app_id, args.app_id)
    win.set_wm_name(args.app_id)
    gc = win.create_gc(foreground=screen.black_pixel)
    win.map()
    d.xinput_query_version()
    opcode = d.query_extension(xinput.extname).major_opcode
    uses = {xinput.MasterPointer: "master pointer", xinput.MasterKeyboard: "master keyboard",
            xinput.SlavePointer: "slave pointer", xinput.SlaveKeyboard: "slave keyboard",
            xinput.FloatingSlave: "floating slave"}
    absolute = {}

    def query(deviceid):
        devices = d.xinput_query_device(deviceid).devices
        for dev in devices:
            modes = [c.mode for c in dev.classes
                     if c.type == xinput.ValuatorClass and c.number in (0, 1)]
            absolute[dev.deviceid] = (all(m == xinput.ModeAbsolute for m in modes)
                                      if modes else None)
        return devices

    devices = query(xinput.AllDevices)
    screen.root.xinput_select_events([(xinput.AllMasterDevices, xinput.RawMotionMask)])
    d.sync()
    log("start", kind="raw", pid=os.getpid(), display=os.environ.get("DISPLAY"))
    log("devices", devices=[dict(id=dev.deviceid, name=dev.name, use=uses.get(dev.use, dev.use),
                                 attachment=dev.attachment, absolute=absolute[dev.deviceid])
                            for dev in devices])
    while clock.running():
        while d.pending_events():
            e = d.next_event()
            if (e.type == ge.GenericEventCode and e.extension == opcode
                    and e.evtype == xinput.RawMotion):
                # python-xlib keeps a raw event's body past the GenericEvent
                # header as bytes: xXIRawEvent's deviceid is at 0 there, its
                # sourceid (the slave that moved) at 10.
                device, = struct.unpack_from("=H", e.data, 0)
                source, = struct.unpack_from("=H", e.data, 10)
                # A sourceid of 0 names no device.
                if source and source not in absolute:
                    query(source)
                log("raw", device=device, source=source, absolute=absolute.get(source))
        win.fill_rectangle(gc, 0, 0, w, h)
        d.flush()
        time.sleep(0.004)
    log("stop")


def main():
    kinds = {"sdl": run_sdl, "xlib": run_xlib, "raw": run_raw}
    parser = argparse.ArgumentParser()
    parser.add_argument("kind", choices=kinds)
    parser.add_argument("--log", required=True)
    parser.add_argument("--app-id", default="lockprobe")
    parser.add_argument("--size", type=size_arg, default=(800, 600))
    parser.add_argument("--arm-file")
    parser.add_argument("--seconds", type=float, default=300)
    parser.add_argument("--fullscreen", action="store_true")
    parser.add_argument("--start-fullscreen", action="store_true")
    parser.add_argument("--mode", type=size_arg)
    parser.add_argument("--no-xi2", action="store_true")
    parser.add_argument("--confine", action="store_true")
    parser.add_argument("--blank-cursor", action="store_true")
    parser.add_argument("--no-xfixes", action="store_true")
    parser.add_argument("--no-warp", action="store_true")
    parser.add_argument("--churn", type=int, default=0)
    args = parser.parse_args()
    log = Log(args.log)
    clock = Clock(args.seconds, args.arm_file)
    try:
        kinds[args.kind](args, log, clock)
    except BaseException as error:
        log("error", error=repr(error))
        raise


if __name__ == "__main__":
    sys.exit(main())
