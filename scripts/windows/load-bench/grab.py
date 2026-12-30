import ctypes as c
import os
import threading
import time

import cv2
import win32gui
import win32process
import windows_capture as wc

cv2.setNumThreads(1)
c.windll.user32.SetThreadDpiAwarenessContext(-4)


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
                dx, dy = self.origin
                if a.shape[1] == x1:
                    dx = 0
                if a.shape[0] == y1:
                    dy = 0
                if dx < 0 or dy < 0 or a.shape[1] < x1 + dx or a.shape[0] < y1 + dy:
                    dx = max((a.shape[1] - x1) // 2, 0)
                    dy = max(a.shape[0] - y1 - dx, 0)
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
