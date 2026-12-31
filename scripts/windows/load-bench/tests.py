import unittest
from types import SimpleNamespace

import numpy as np

from analyze import compare
from animation import sequence, timing_ok, fingerprint
from contention import reduced, work_sample
from contentionguest import loads
from grab import capture_origin
from detail import measure
from feed import assets, movement, travel
from link import summarize
from pauses import breakdown
from pulse import classify
from screen_review import compare as compare_screen
from vision import match_original, measure_arrivals


class BenchChecks(unittest.TestCase):
    def test_short_run_keeps_the_same_workloads_and_a_separate_identity(self):
        import hashlib

        args = ((74, 93, 128, 128, 93, 74), 2100, 750)
        full = sequence(False, *args)
        screen = sequence(True, *args)
        self.assertEqual(tuple(full), args)
        self.assertEqual(screen.levels, (74, 82, 93, 128))
        self.assertLessEqual(
            (screen.duration_ms + screen.settle_ms) * len(screen.levels), 9000
        )
        h = hashlib.sha256(b"fixed")
        self.assertNotEqual(fingerprint(h, full), fingerprint(h, screen))
        reverse = screen._replace(levels=screen.levels[::-1])
        self.assertNotEqual(fingerprint(h, screen), fingerprint(h, reverse))

    def test_short_runs_reject_a_late_or_truncated_measurement(self):
        for short in (False, True):
            config = sequence(short, (93,), 2100, 750)
            t = config.duration_ms / 1000
            self.assertTrue(timing_ok(config, t, t))
            self.assertFalse(timing_ok(config, t - 0.1, t - 0.1))
            self.assertFalse(timing_ok(config, t, t + 0.06))
            self.assertFalse(timing_ok(config, t, float("nan")))
            self.assertFalse(timing_ok(config, float("inf"), t))
            self.assertEqual(timing_ok(config, t + 0.05, t), not short)

    def test_short_threads_count_even_between_cpu_timer_ticks(self):
        q = SimpleNamespace(tids={1: "CPU 0/WHPX", 2: "worker", 3: "worker"})
        a = [1, {}, {1: 0, 2: 4}, [2, 1, 5], {1: 88, 2: 99}, 1000, 4.0]
        b = [2, {}, {1: 0, 2: 4.5}, [2, 2, 6], {1: 125, 3: 100}, 1345, 5.5]
        result = summarize(a, b, q, {})
        self.assertEqual(result["cycles"], {"vcpu": 37})
        self.assertEqual(result["threads"], {"worker": 500})
        self.assertEqual(result["process_cycles"], 345)
        self.assertEqual(result["process_cpu_ms"], 1500)
        self.assertEqual(result["host_pct"], 50)

    def test_counter_reset_is_not_an_efficiency_gain(self):
        q = SimpleNamespace(tids={})
        a = [1, {}, {}, [2, 1, 5], {}, 200, 4.0]
        b = [2, {}, {}, [3, 1, 6], {}, 199, 4.25]
        with self.assertRaises(ValueError):
            summarize(a, b, q, {})

    def test_capture_uses_physical_client_pixels(self):
        frame = (2063, 3588, 4)
        bounds = (3588, 2063)
        size = (3584, 2016)
        self.assertEqual(capture_origin(size, (2, 45), bounds, frame), (2, 45))
        self.assertEqual(capture_origin(size, (2, 45), bounds, (2016, 3584, 4)), (0, 0))
        with self.assertRaises(RuntimeError):
            capture_origin((2389, 1344), (-41, 33), bounds, frame)
        with self.assertRaises(RuntimeError):
            capture_origin(size, (2, 45), bounds, (1400, 2500, 4))

    def test_scroll_requires_agreement(self):
        rng = np.random.default_rng(26)
        a = rng.integers(0, 256, (224, 360), dtype=np.uint8)
        b = np.roll(a, -9, axis=0)
        self.assertEqual(movement(b, a)[0], 9)
        b[:, 120:] = a[:, 120:]
        self.assertEqual(movement(b, a)[0], 0)
        self.assertEqual(movement(a, a)[0], 0)
        b[:, 120:240] = np.roll(a[:, 120:240], -9, axis=0)
        self.assertEqual(movement(b, a)[0], 9)

    def test_unfilled_and_prefetched_tiles(self):
        rows = [[i, 1, 2, 3, 4, 110, 1, 140, 16, 1] for i in range(80)]
        rows[1][5] = 0
        sample = dict(
            visibleHeight=100,
            offsets=[[10, 0], [110, 0], [210, 4000], [220, 4000]],
            rects=[[0, 0, 0, 40, 100], [1, 50, 0, 40, 100]],
            assets=rows,
            height=4100,
            width=100,
            end=220,
            reads=80 * 16,
            decoded=79,
        )
        a = assets(sample, 0)
        self.assertEqual(a["visible_tiles"], 2)
        self.assertEqual(a["missed_tiles"], 1)
        self.assertEqual(a["blank_area_pct"], 75)
        self.assertEqual(a["visible_wait_p95"], 200)
        sample["reads"] -= 1
        with self.assertRaises(RuntimeError):
            assets(sample, 0)

    def test_scroll_time_includes_stalls_excludes_idle_after_threshold(self):
        t = [10, 40, 60, 675, 695, 705, 800]
        frames = [[2.0, v] for v in [20, 50, 50, 0, 60, 60, -50]]
        r = travel(t, frames, 0, 1250, 0.1)
        self.assertEqual(r["sustained_motion_ms"], 10)
        self.assertEqual(r["distance_2400_ms"], 705)
        self.assertEqual(r["travel_gap_max"], 635)
        self.assertEqual(r["travel_over100"], 1)
        self.assertEqual(r["full_motion_over100"], 2)
        self.assertIsNone(travel(t, frames, 0, 695, 0.1)["distance_2400_ms"])

    def test_samples_must_be_inside_pause(self):
        samples = [
            dict(
                at=t, stats=[round(t * 1e9), 0, 0, i * 16], nic=[i * 512], events=i * 5
            )
            for i, t in enumerate([0, 0.1, 0.2, 0.3, 0.4, 0.5])
        ]
        d = dict(
            inputs=[0, 601],
            times=[99, 399, 450],
            frames=[[3, 1], [3, 800], [3, 3]],
            window_size=[1680, 944],
            samples=samples,
        )
        x = breakdown(d)[0]
        self.assertEqual(
            (x["app_cpu_ms"], x["app_read_bytes"], x["nic_rx_kib"], x["guest_events"]),
            (200, 32, 1, 10),
        )

    def test_comparison_retains_stalled_runs(self):
        def row(dist, ok, gap=50):
            return dict(
                protocol="p",
                store=dict(
                    route_ok=ok, distance_2400_ms=dist, gap_max=gap, window_size=[10, 9]
                ),
            )

        a = [row(2500, True), row(None, False, 1200)]
        b = [row(2000, True)]
        report = compare(a, b)[0]
        self.assertEqual(report["before"]["metrics"]["gap_max"]["median"], 625)
        self.assertEqual(report["before"]["valid"], 1)
        self.assertEqual(report["before"]["n"], 2)
        self.assertEqual(report["changes"]["distance_2400_ms"]["pct"], -20.0)
        self.assertEqual(report["changes"]["distance_2400_ms"]["flag"], "few")
        b[0]["store"]["window_size"] = [20, 18]
        with self.assertRaises(ValueError):
            compare(a, b)

    def test_peak_is_one_thread_across_the_whole_pause(self):
        def sample(t, u, v, w):
            return dict(
                time=t,
                cpu=(u + v) * 1000000,
                ready=(u + v + 100) * 1000000,
                reads=t,
                faults=0,
                pageins=0,
                switches=0,
                us=120,
                threads=[[1, u * 1000000, 0, 1], [2, v * 1000000, 0, 3], w],
            )

        rows = [
            sample(0, 0, 0, [3, 0, 0, 1]),
            sample(0.1, 70, 0, [3, 100000000, 0, 1]),
            sample(0.2, 72, 70, [4, 200000000, 0, 1]),
        ]
        data = dict(rows=rows, initial_thread=1)
        result = measure(data, 0, 0.2)
        self.assertEqual(result["max_single_thread_pct"], 36)
        self.assertEqual(result["initial_thread_ms"], 72)
        self.assertEqual(result["long_lived"], 2)
        self.assertTrue(result["initial_is_peak"])
        self.assertEqual(measure(data, 0, 0.05), {})

    def test_missing_input_cannot_count_as_a_pause(self):
        empty = dict(
            store=dict(route_ok=False, events=0, gap_max=5100), protocol="test"
        )
        live = dict(store=dict(route_ok=True, events=784, gap_max=90), protocol="test")
        result = compare([empty, live], [live])[0]["before"]
        self.assertEqual(result["metrics"]["gap_max"]["median"], 90)
        self.assertEqual((result["valid"], result["n"], result["no_input"]), (1, 2, 1))

    def test_state(self):
        def row(cpu, reads, ok=True):
            return dict(
                cpu=[cpu * 1000000, 0],
                counts={"rt-shape-downloads": reads},
                verified=ok,
                n=18,
            )

        before = row(700, 72)
        self.assertEqual(classify(before, row(1, 0)), "reused")
        self.assertEqual(classify(before, row(630, 71)), "redrawn")
        self.assertEqual(classify(before, row(280, 32)), "mixed")
        self.assertEqual(classify(before, row(630, 0)), "unknown")
        self.assertEqual(classify(before, row(1, 0, False)), "invalid")
        self.assertEqual(classify(row(5, 0), row(5, 0)), "unknown")

    def test_terminal_frame_and_reversion(self):
        bad = [30.0] * 18
        good = [0.0] * 18
        frames = [bad, good, good, bad, good]
        self.assertEqual(
            measure_arrivals([-10, 50, 90, 200, 210], frames, good, 315)[2]["by"], 210
        )
        self.assertIsNone(
            measure_arrivals([-10, 50, 90, 200, 210], frames, good, 300)[2]["by"]
        )
        self.assertIsNone(
            measure_arrivals([-10, 50, 90, 200, 210], frames, bad, 410)[1]["by"]
        )
        self.assertIsNone(measure_arrivals([-10, 50], [bad, bad], good, 300)[1]["by"])
        with self.assertRaises(RuntimeError):
            measure_arrivals([10, 9], [bad, good], good, 99)

    def test_order_is_part_of_the_contract(self):
        rng = np.random.default_rng(189)
        rgba = rng.integers(0, 256, (18, 96, 96, 4), dtype=np.uint8)
        visible = rgba[:, 16:-16, 16:-16, :3][:, :, :, ::-1].copy()
        self.assertEqual(match_original(visible, rgba)["bad"], [])
        visible[[6, 11]] = visible[[11, 6]]
        visible[2] = 0
        self.assertEqual(match_original(visible, rgba)["bad"], [2, 6, 11])


class ContentionChecks(unittest.TestCase):
    def test_profile_is_mirrored_and_bounded(self):
        self.assertEqual(loads(8), [0, 7, 8, 8, 7, 0])
        self.assertEqual(loads(64), [0, 15, 16, 16, 15, 0])
        for wrong in (None, 0, 1):
            with self.assertRaises(ValueError):
                loads(wrong)

    def test_keeps_low_counts_and_the_cost_to_background_work(self):
        profile = loads(8)
        rows = []
        for i, workers in enumerate(profile):
            work = dict(
                workers=workers,
                elapsed_ns=1_800_000_000,
                cpu_ns=workers * 1_700_000_000,
                blocks=workers * 180,
            )
            row = work_sample(work, workers)
            n = 26 if i == 2 else 144
            rows.append(dict(row, presents=n, presented_hz=n / 1.8))
        groups = reduced(rows, profile)
        self.assertEqual([r["workers"] for r in groups], [0, 7, 8])
        self.assertEqual(groups[-1]["short_samples"], 1)
        self.assertAlmostEqual(groups[-1]["blocks_per_second"], 800)
        self.assertLess(groups[-1]["lowest_hz"], 15)
        self.assertEqual(groups[0]["short_samples"], 0)
        with self.assertRaises(ValueError):
            reduced(rows[:-1], profile)

    def test_changed_or_missing_work_is_not_a_faster_machine(self):
        work = dict(workers=4, cpu_ns=7_000_000_000, elapsed_ns=1_800_000_000, blocks=8)
        for bad in (
            dict(work, blocks=0),
            dict(work, workers=3),
            dict(work, elapsed_ns=800_000_000),
            dict(work, cpu_ns=9_000_000_000),
        ):
            with self.assertRaises(ValueError):
                work_sample(bad, 4)


class ScreenReviewChecks(unittest.TestCase):
    def setUp(self):
        self.a = self.run_data("a")
        self.b = self.run_data("b")

    @staticmethod
    def run_data(sha):
        return {
            "test": "screen",
            "binary": sha * 64,
            "protocol": "e" * 16,
            "logical_cpus": 16,
            "timing": {
                "levels": [74, 82, 93, 128],
                "duration_ms": 1800,
                "settle_ms": 350,
            },
            "scenes": [
                {
                    "level": level,
                    "glass": 5,
                    "width": 3840,
                    "height": 2160,
                    "refresh": 160,
                    "client": [1664, 936],
                    "start_ns": 0,
                    "end_ns": 1_800_000_000,
                    "query_us": 900,
                    "presents": 144,
                    "host": {
                        "counts": {
                            "rt-presents": 144,
                            "rt-passes": 120000,
                            "rt-managed-copy-bytes": 4096,
                        },
                        "cycles": {
                            "graphics-lane": 20_000_000,
                            "m2v-submit": 10_000_000,
                            "m2v-complete": 10_000_000,
                            "vcpu": 50_000_000,
                        },
                        "process_cycles": 90_000_000,
                        "host_pct": 14.5,
                        "process_cpu_ms": 3600,
                        "interval": 1800,
                    },
                }
                for level in (74, 82, 93, 128)
            ],
        }

    def test_keeps_graphics_and_whole_process_separate(self):
        self.b["scenes"][2]["host"]["cycles"]["graphics-lane"] = 16_000_000
        scene = compare_screen([self.a], [self.b])[2]
        self.assertEqual(scene["before"]["background"], 2)
        self.assertEqual(scene["change_pct"]["gfx"], -10)
        self.assertEqual(scene["change_pct"]["total"], 0)
        self.assertEqual(scene["change_pct"]["fps"], 0)
        self.assertFalse(scene["repeat"])

    def test_keeps_contended_runs_and_flags_load_and_probe_drift(self):
        b2 = self.run_data("b")
        b2["scenes"][0]["host"]["host_pct"] = 25
        b2["scenes"][0]["query_us"] = 14000
        b2["scenes"][0]["host"]["cycles"]["graphics-lane"] = 10_000_000
        rows = compare_screen([self.a], [self.b, b2])
        self.assertEqual(rows[0]["repeat"], ["load", "probe", "spread"])
        self.assertEqual(rows[0]["change_pct"]["gfx"], -12.5)
        self.assertFalse(rows[1]["repeat"])

    def test_standby_can_take_over_completion(self):
        cycles = self.b["scenes"][2]["host"]["cycles"]
        cycles["m2v-standby"] = cycles.pop("m2v-complete")
        self.assertEqual(compare_screen([self.a], [self.b])[2]["change_pct"]["gfx"], 0)
        del cycles["m2v-standby"]
        with self.assertRaises(ValueError):
            compare_screen([self.a], [self.b])

    def test_workload_change_requires_review(self):
        self.b["scenes"][0]["host"]["counts"]["rt-passes"] = 110000
        self.assertEqual(compare_screen([self.a], [self.b])[0]["repeat"], ["work"])

    def test_rejects_mixed_protocols_or_incomplete_scenes(self):
        for key, value in [
            ("protocol", "f" * 16),
            ("test", "curve"),
            ("logical_cpus", 32),
            ("logical_cpus", 0),
            ("scenes", self.b["scenes"][:-1]),
        ]:
            with self.subTest(key=key), self.assertRaises(ValueError):
                compare_screen([self.a], [dict(self.b, **{key: value})])
        for key, value in [
            ("presents", 145),
            ("refresh", 144),
            ("glass", 0),
            ("client", [1728, 972]),
            ("query_us", float("nan")),
        ]:
            b = self.run_data("b")
            b["scenes"][2][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                compare_screen([self.a], [b])

    def test_one_binary_per_label_and_two_populated_groups(self):
        with self.assertRaises(ValueError):
            compare_screen([self.a, self.b], [self.b])
        with self.assertRaises(ValueError):
            compare_screen([], [self.b])
        self.b["scenes"][0]["host"]["cycles"].pop("m2v-submit")
        with self.assertRaises(ValueError):
            compare_screen([self.a], [self.b])


if __name__ == "__main__":
    unittest.main()
