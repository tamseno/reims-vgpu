import ctypes as c
import os
import threading
import time

import cv2
import win32gui
import win32process
import windows_capture as wc

cv2.setNumThreads(1)
# This handle is pointer-sized. An untyped -4 may become 0x00000000fffffffc
# on x64, leaving the caller in virtualized desktop coordinates.
set_thread_dpi = c.windll.user32.SetThreadDpiAwarenessContext
set_thread_dpi.argtypes = [c.c_void_p]
set_thread_dpi.restype = c.c_void_p
if not set_thread_dpi(c.c_void_p(-4)):
    raise RuntimeError("Cannot obtain physical client coordinates")


def capture_origin(size, origin, extent, shape):
    width, height = size
    if (shape[1], shape[0]) == size:
        return 0, 0
    x, y = origin
    outer_width, outer_height = extent
    if (shape[1], shape[0]) != (outer_width, outer_height):
        raise RuntimeError("Window capture bounds changed")
    if x < 0 or y < 0 or x + width > outer_width or y + height > outer_height:
        raise RuntimeError("Client coordinates and capture pixels disagree")
    return x, y


def guard():
    h = int(os.environ["W8HWND"])
    pid = int(os.environ["W8TARGET"])
    assert (
        pid > 0
        and pid != 16344
        and win32process.GetWindowThreadProcessId(h)[1] == pid
        and win32gui.IsWindowVisible(h)
        and not win32gui.IsIconic(h)
    )
    return h


class Grab:
    def __init__(self, period=14, step=3, roi=None):
        self.samples = []
        self.loss = False
        self.ready = threading.Event()
        self.h = h = guard()
        x, y = win32gui.ClientToScreen(h, (0, 0))
        x0, y0, x1, y1 = win32gui.GetClientRect(h)
        self.size = (x1, y1)
        rect = (c.c_long * 4)()
        assert c.windll.dwmapi.DwmGetWindowAttribute(h, 9, rect, 16) == 0
        self.rect = list(rect)
        self.origin = (x - rect[0], y - rect[1])
        self.period = period
        self.roi = roi
        self.step = step
        self.cap = wc.WindowsCapture(
            cursor_capture=False, minimum_update_interval=period, window_hwnd=h
        )

        @self.cap.event
        def on_frame_arrived(frame, control):
            try:
                t = time.perf_counter()
                pts = frame.timespan / 10000000
                if self.samples and pts - self.samples[-1][0] < period / 1000 * 0.75:
                    return
                if self.samples and pts - self.samples[0][0] > 30:
                    control.stop()
                    return
                a = frame.frame_buffer
                if not self.samples:
                    self.shape = a.shape
                dx, dy = capture_origin(
                    self.size,
                    self.origin,
                    (rect[2] - rect[0], rect[3] - rect[1]),
                    a.shape,
                )
                x2, y2, x3, y3 = roi or (0, 0, x1, y1)
                self.samples.append(
                    (
                        pts,
                        t,
                        a[
                            dy + y2 : dy + y3 : step, dx + x2 : dx + x3 : step, :3
                        ].copy(),
                    )
                )
                self.ready.set()
            except Exception as e:
                self.loss = str(e)
                self.ready.set()
                control.stop()

        @self.cap.event
        def on_closed():
            self.loss = True
            self.ready.set()

    def __enter__(self):
        self.ctl = self.cap.start_free_threaded()
        if not self.ready.wait(3) or self.loss:
            self.ctl.stop()
            raise ValueError(str(self.loss))
        return self

    def __exit__(self, *_):
        self.ctl.stop()
        assert not self.loss and guard() == self.h
