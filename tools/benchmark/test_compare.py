"""Local deterministic regression suite; no PresentMon capture or real GPU needed."""
import io
import csv
import json
import random
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

import compare

HERE = Path(__file__).resolve().parent


def capture(intervals, metric="MsBetweenPresents", sep=",", pid=42, chain="0x1", extra=()):
    output = io.StringIO(newline="")
    writer = csv.writer(output, delimiter=sep)
    writer.writerow(["Application", "ProcessID", "SwapChainAddress", "FrameType", metric])
    writer.writerows([["VODKA.exe", pid, chain, "Application", ms] for ms in intervals])
    writer.writerows(extra)
    return output.getvalue()


def displayed(rows):
    return ("Application,ProcessID,SwapChainAddress,MsBetweenPresents,DisplayedTime\n"
            + "".join(f"vodka.exe,42,0x1,{app},{shown}\n" for app, shown in rows))


def changed(rows):
    return ("Application,ProcessID,SwapChainAddress,MsBetweenPresents,MsBetweenDisplayChange,MsBetweenAppStart\n"
            + "".join(f"vodka.exe,42,0x1,{app},{shown},40\n" for app, shown in rows))


def busy(rows):
    return ("Application;ProcessID;SwapChainAddress;FrameType;MsBetweenPresents;MsGPUBusy;MsCPUBusy;DisplayedTime\n"
            + "".join(f"vodka.exe;42;0x1;Application;{ms};{gpu};{cpu};40\n" for ms, gpu, cpu in rows))


class BenchTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)

    def put(self, text, file="A.csv", enc="utf-8-sig"):
        path = self.root / file
        path.write_bytes(text.encode(enc))
        return path

    def cli(self, *args):
        return subprocess.run([sys.executable, "-B", HERE / "compare.py", *args],
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, encoding="utf-8")

    def test_constant(self):
        m = compare.stats([20] * 1000)
        self.assertEqual((m["low01"], m["low1"], m["fps"]), (50, 50, 50))
        self.assertEqual((m["p50"], m["p95"], m["p99"], m["p999"]), (20, 20, 20, 20))

    def test_weighted_fps(self):
        self.assertEqual(compare.stats([10, 30] * 50)["fps"], 50)

    def test_thresholds(self):
        m = compare.stats([10] * 997 + [50, 100, 5000])
        self.assertEqual([m[k] for k in ("ge50", "ge100", "max", "p999")], [3, 2, 5000, 100])
        self.assertAlmostEqual(m["rate50"], 3 * 60000 / 15120)
        self.assertAlmostEqual(m["low01"], 0.2)
        self.assertAlmostEqual(m["low1"], 10000 / (70 + 50 + 100 + 5000))

    def test_nearest_rank_and_tail_round_up(self):
        m = compare.stats(list(range(1, 102)))
        self.assertEqual([m[k] for k in ("p50", "p95", "p99")], [51, 96, 100])
        self.assertAlmostEqual(m["low1"], 2000 / 201)

    def test_undersampling(self):
        with self.assertRaises(ValueError):
            compare.stats([10] * 99)
        m = compare.stats([10] * 999)
        self.assertIsNone(m["p999"])
        self.assertIsNone(m["low01"])

    def test_quoted_decimal_and_noise(self):
        content = capture(["16,5"] * 100, extra=[["other, process.exe", 99, "0x1", "Application", 500]])
        result = compare.analyze(self.put(content))
        self.assertEqual(result["metrics"]["max"], 16.5)
        self.assertEqual(result["metrics"]["frames"], 100)

    def test_encodings(self):
        for sep, encoding in [(";", "utf-8-sig"), ("\t", "utf-16"), (",", "utf-8")]:
            result = compare.analyze(self.put(capture(["12,5"] * 101, "FrameTime", sep), enc=encoding))
            self.assertEqual(result["metric"], "FrameTime")
            self.assertEqual(result["metrics"]["fps"], 80)

    def test_bad_rows(self):
        m = compare.analyze(self.put(capture(["NA", "", "inf", "NaN", -1, 0, "1e309", "1_5"] + [10] * 100)))
        self.assertEqual(m["invalid"], 8)
        self.assertEqual(m["metrics"]["frames"], 100)

    def test_ambiguous_swapchains(self):
        path = self.put(capture([25] * 100, extra=[["vodka.exe", 42, "0x2", "Application", 5]] * 150))
        with self.assertRaisesRegex(ValueError, "--streams"):
            compare.analyze(path)
        self.assertEqual(compare.analyze(path, 2)["metrics"]["fps"], 40)
        self.assertNotEqual(compare.analyze(path, 1)["chain"], compare.analyze(path, 2)["chain"])
        self.assertEqual(self.cli(path, path, "--streams", "2,1").returncode, 0)

    def test_multiple_pid(self):
        path = self.put(capture([10] * 120, extra=[["vodka.exe", 81, "0x1", "Application", 40]] * 130))
        with self.assertRaises(ValueError):
            compare.analyze(path)
        self.assertEqual(compare.analyze(path, 1)["pid"], "81")

    def test_generated_rejected(self):
        for frame_type in ("Repeated", "Intel XeSS-FG", "AMD AFMF", "Generated"):
            with self.assertRaises(ValueError):
                compare.analyze(self.put(capture([10] * 170, extra=[["vodka.exe", 42, "0x1", frame_type, 10]])))

    def test_consistent_metrics(self):
        a = self.put(capture([10] * 170))
        b = self.put(capture([10] * 170, "MsBetweenAppStart"), "B.csv")
        with self.assertRaises(ValueError):
            compare.summarize([compare.analyze(a), compare.analyze(b)])

    def test_malformed_headers_data(self):
        for content in ("", "MsBetweenPresents,MsBetweenPresents\n20,20",
                        "FrameTime,Application\n20", "AvgFPS\n100\n", "Application,FrameTime\nother.exe,10"):
            with self.assertRaises(ValueError):
                compare.analyze(self.put(content))

    def test_preferred_metric(self):
        content = "MsBetweenAppStart,FrameTime,MsBetweenPresents\n" + "999,100,10\n" * 100
        m = compare.analyze(self.put(content))
        self.assertEqual(m["metrics"]["fps"], 100)
        self.assertTrue(m["missing"])

    def test_repeated_medians(self):
        runs = [compare.analyze(self.put(capture([ms] * count))) for ms, count in
                [(10, 2500), (10, 3000), (20, 9000), (5, 4000), (5, 999), (8, 2000)]]
        report = compare.summarize(runs)
        self.assertEqual(report["median_of_runs"]["fps"], {"a": 100, "b": 125, "delta": 25})
        self.assertIsNone(report["median_of_runs"]["low01"]["delta"])
        self.assertTrue(report["warnings"])

    def test_cli_json(self):
        a = self.put(capture([20] * 3000))
        b = self.put(capture([10] * 6000), "Б.csv")
        result = self.cli(a, b, "--json")
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report["median_of_runs"]["fps"]["delta"], 50)
        self.assertNotIn(str(a), result.stdout)

    def test_cli_errors(self):
        path = self.put(capture([20] * 3000))
        for args in [(path,), (path, path, "--streams", "1"), (path, path, "--streams", "0,-1")]:
            result = self.cli(*args)
            self.assertNotEqual(result.returncode, 0)
            self.assertNotIn("Traceback", result.stderr)

    def test_adjacent_vs_isolated(self):
        # Same distribution, very different stalls.
        joined = compare.stats([80] * 4 + [1000 / 60] * 7196)
        separate = compare.stats(([80] + [1000 / 60] * 1799) * 4)
        for key in ("fps", "low1", "p99", "ge50", "rate50", "time50"):
            self.assertEqual(joined[key], separate[key])
        self.assertEqual((joined["episodes50"], joined["longest50"]), (1, 320))
        self.assertEqual((separate["episodes50"], separate["longest50"]), (4, 80))
        self.assertAlmostEqual(separate["episode_rate50"], 4 * joined["episode_rate50"])

    def test_intervals_and_gaps(self):
        values = [10] * 98 + [33.332, 33.333, 49.999, 50, "NA", 60, 100]
        m = compare.analyze(self.put(capture(values)))["metrics"]
        self.assertEqual([m[k] for k in ("ge33", "ge50", "ge100")], [5, 3, 1])
        self.assertEqual((m["episodes50"], m["longest50"]), (2, 160))
        self.assertAlmostEqual(m["time50"], 210 * 60 / m["seconds"])
        self.assertAlmostEqual(m["episode_rate50"], 2 * 60 / m["seconds"])

    def test_pacing_uses_adjacent_pairs_before_sorting(self):
        even = compare.stats([10] * 100 + [90] * 100)
        uneven = compare.stats([10, 90] * 100)
        self.assertEqual(even["fps"], uneven["fps"])
        self.assertEqual((even["step_p99"], uneven["step_p99"]), (0, 80))
        self.assertEqual(even["step_max"], 80)
        gap = compare.analyze(self.put(capture([10] * 100 + ["NA"] + [90] * 100)))["metrics"]
        self.assertEqual((gap["step_p99"], gap["step_max"]), (0, 0))
        partial = compare.stats([10, 90] * 50)
        self.assertIsNone(partial["step_p99"])
        self.assertEqual(partial["step_max"], 80)
        gaps = compare.stats([10, 90] * 50, set(range(100)))
        self.assertIsNone(gaps["step_max"])

    def test_multiple_runs_cannot_be_joined_by_repeating_headers(self):
        raw = capture([10] * 100) + "\ufeff" + capture([90] * 100)
        with self.assertRaisesRegex(ValueError, "Повторный заголовок"):
            compare.analyze(self.put(raw))

    def test_new_presentmon_display_changes_are_not_automatically_dropped(self):
        run = compare.analyze(self.put(changed([(10, "NA"), (10, 20)] * 101)))
        self.assertEqual((run["metric"], run["display_metric"], run["display_samples"]),
                         ("MsBetweenPresents", "MsBetweenDisplayChange", 101))
        m = run["metrics"]
        self.assertEqual((m["fps"], m["display_fps"], m["display_p99"]), (100, 50, 20))
        self.assertIsNone(m["display_missing_pct"])
        bad = compare.analyze(self.put(changed([(10, 20)] * 100 + [(10, "bad")])))
        self.assertEqual(bad["metrics"]["fps"], 100)
        self.assertEqual(bad["display_invalid"], 1)
        self.assertIsNone(bad["metrics"]["display_fps"])

    def test_legacy_drop_flag_keeps_present_and_excludes_display(self):
        raw = ("msBetweenPresents,msBetweenDisplayChange,Dropped\n10,0,0\n"
               + "10,20,0\n10,0,1\n" * 100)
        run = compare.analyze(self.put(raw))
        m = run["metrics"]
        self.assertEqual((m["fps"], m["display_fps"], run["display_samples"]), (100, 50, 100))
        self.assertAlmostEqual(m["display_missing_pct"], 10000 / 201)
        self.assertIsNone(compare.analyze(self.put(raw + "10,20,?\n"))["metrics"]["display_fps"])

    def test_display_metrics_stay_separate_across_formats(self):
        a = compare.analyze(self.put(changed([(10, 20)] * 110)))
        b = compare.analyze(self.put(displayed([(20, 40)] * 110)))
        result = compare.summarize([a, b])
        self.assertEqual(result["paired"]["fps"]["median"], -50)
        self.assertIsNone(result["paired"]["display_fps"]["median"])
        self.assertIsNone(result["median_of_runs"]["display_p99"]["delta"])
        self.assertTrue(any("источники показа" in w for w in result["warnings"]))
        c = compare.analyze(self.put("FrameTime,DisplayedTime,MsBetweenDisplayChange\n" + "20,25,55\n" * 100))
        self.assertEqual((c["display_metric"], c["metrics"]["display_fps"]), ("DisplayedTime", 40))

    @unittest.skipUnless(shutil.which("node"), "optional parity check requires Node.js")
    def test_html_report_matches_cli_without_a_browser(self):
        # The first script is the offline calculation layer, before any DOM bindings.
        layer = (HERE / "Compare-Frames.html").read_text(encoding="utf-8").split("<script>", 1)[1].split("</script>", 1)[0]
        script = layer + """
const files=JSON.parse(require('fs').readFileSync(0,'utf8'));
console.log(JSON.stringify(summarize(files.map(s=>analyze(parse(s),0)))));
"""
        left = changed([(10, "NA"), (10, 20)] * 101)
        for right in [changed([(10, 20)] * 100 + [("NA", 20)] + [(90, 20)] * 100),
                      displayed([(20, 40)] * 110),
                      "msBetweenPresents,msBetweenDisplayChange,Dropped\n10,0,0\n" + "10,20,0\n10,0,1\n" * 100]:
            expected = compare.summarize([compare.analyze(self.put(text)) for text in [left, right]])
            process = subprocess.run(["node", "-e", script], input=json.dumps([left, right]),
                                     capture_output=True, encoding="utf-8", check=True)
            self.assertEqual(expected, json.loads(process.stdout))

    def test_shown_and_presented_do_not_mix(self):
        records = [(10, 20), (10, "NA")] * 101
        r = compare.analyze(self.put(displayed(records)))
        m = r["metrics"]
        self.assertEqual((m["fps"], m["display_fps"], m["display_p99"]), (100, 50, 20))
        self.assertEqual((m["display_missing_pct"], r["invalid"], r["display_invalid"]), (50, 0, 0))
        self.assertTrue(r["unknown_type"])
        r = compare.analyze(self.put(displayed([("NA", 40)] * 110 + [(20, "NA")] * 110)))
        self.assertEqual((r["metrics"]["fps"], r["metrics"]["display_fps"]), (50, 25))

    def test_unavailable_display_does_not_invent_frames(self):
        ok = compare.analyze(self.put(displayed([(10, 10)] * 101)))
        none = compare.analyze(self.put(capture([10] * 101)))
        few = compare.analyze(self.put(displayed([(10, 10)] * 99 + [(10, "NA")])))
        bad = compare.analyze(self.put(displayed([(10, 10)] * 100 + [(10, "oops")])))
        for run in (none, few, bad):
            self.assertIsNone(run["metrics"]["display_fps"])
            self.assertIsNone(run["metrics"]["display_p99"])
            pair = compare.summarize([ok, run])["paired"]["display_fps"]
            self.assertEqual(pair, {"deltas": [None], "median": None})
        self.assertEqual(few["metrics"]["display_missing_pct"], 1)
        self.assertEqual(bad["display_invalid"], 1)
        self.assertIsNone(bad["metrics"]["display_missing_pct"])
        self.assertIsNone(none["metrics"]["display_missing_pct"])

    def test_busy_is_neither_fps_nor_display_time(self):
        run = compare.analyze(self.put(busy([(20, "0,0", "6,5")] * 50 + [(20, 32, 8)] * 49 + [(20, 70, 90)])))
        m = run["metrics"]
        self.assertEqual((m["fps"], m["p50"], m["display_fps"]), (50, 20, 25))
        self.assertEqual((m["gpu_busy_p50"], m["gpu_busy_p99"]), (16, 32))
        self.assertEqual((m["cpu_busy_p50"], m["cpu_busy_p99"]), (7.25, 8))
        self.assertEqual(run["busy_invalid"], {"gpu_busy": 0, "cpu_busy": 0})

    def test_busy_only_considers_valid_intervals_in_selected_stream(self):
        csv_text = (busy([(20, 11, 6)] * 100 + [("NA", "NA", -1), (0, 1000, "bad")])
                    + "vodka.exe;42;0x2;Application;40;31;20;40\n" * 100
                    + "other.exe;42;0x1;Application;20;87;50;40\n" * 100)
        path = self.put(csv_text)
        run = compare.analyze(path, 1)
        self.assertEqual(run["invalid"], 2)
        self.assertEqual(run["metrics"]["gpu_busy_p50"], 11)
        self.assertEqual(run["metrics"]["cpu_busy_p99"], 6)
        self.assertEqual(compare.analyze(path, 2)["metrics"]["gpu_busy_p50"], 31)

    def test_busy_bad_data_disables_only_one_channel(self):
        for value in ("", "NA", "n/a", "NaN", "inf", "1e309", "1e308", "1e-500", "-1", "3%", "0x0"):
            with self.subTest(value=value):
                run = compare.analyze(self.put(busy([(20, 11, 6)] * 100 + [(60, value, "0.00")])))
                m = run["metrics"]
                self.assertEqual((m["frames"], m["ge50"], m["display_fps"]), (101, 1, 25))
                self.assertEqual((m["gpu_busy_p50"], m["gpu_busy_p99"]), (None, None))
                self.assertEqual((m["cpu_busy_p50"], m["cpu_busy_p99"]), (6, 6))
                self.assertEqual(run["busy_invalid"], {"gpu_busy": 1, "cpu_busy": 0})

    def test_busy_optional_fields_and_legacy_aliases(self):
        old = compare.analyze(self.put("FrameTime,GPUBusy,CPUBusy\n" + "20,10,5\n" * 100))
        self.assertEqual((old["metrics"]["gpu_busy_p50"], old["metrics"]["cpu_busy_p99"]), (10, 5))
        prefer = compare.analyze(self.put("FrameTime,GPUBusy,MSGpuBusy\n" + "20,10,15\n" * 100))
        self.assertEqual(prefer["metrics"]["gpu_busy_p50"], 15)
        self.assertIsNone(prefer["metrics"]["cpu_busy_p99"])
        absent = compare.analyze(self.put("FrameTime,MsGPUTime,MsGPULatency,MsCPUWait\n" + "20,10,5,4\n" * 100))
        self.assertEqual(absent["busy_invalid"], {})
        self.assertIsNone(absent["metrics"]["gpu_busy_p50"])
        report = compare.summarize([old, prefer, old, absent])
        self.assertEqual(report["paired"]["gpu_busy_p50"], {"deltas": [5, None], "median": None})
        self.assertEqual(report["median_of_runs"]["gpu_busy_p50"], {"a": 10, "b": None, "delta": None})
        self.assertTrue(any("MsCPUBusy" in w for w in report["warnings"]))
        self.assertEqual(report["paired"]["fps"]["median"], 0)

    def test_busy_cli_json_and_console(self):
        a = self.put(busy([(20, 10, 7)] * 100))
        b = self.put(busy([(20, 13, 5)] * 100), "B.csv")
        out = self.cli(a, b)
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertIn("GPU Busy", out.stdout)
        self.assertIn("CPU Busy", out.stdout)
        report = json.loads(self.cli(a, b, "--json").stdout)
        self.assertEqual(report["paired"]["gpu_busy_p50"]["median"], 3)
        self.assertEqual(report["median_of_runs"]["cpu_busy_p99"]["delta"], -2)

    def test_median_of_paired_changes_can_disagree(self):
        runs = [compare.analyze(self.put(capture([1000 / fps] * (fps * 90)))) for fps in (55, 62, 60, 59, 65, 64)]
        report = compare.summarize(runs)
        self.assertAlmostEqual(report["median_of_runs"]["fps"]["delta"], 2)
        self.assertAlmostEqual(report["paired"]["fps"]["median"], -1)
        self.assertTrue(any("расходится" in w for w in report["warnings"]))

    def test_random_permutation_distribution_only(self):
        rng = random.Random(391)
        for n in (100, 101, 999, 1000, 1001, 4012):
            times = [rng.triangular(2, 90, 8) for _ in range(n)]
            first = compare.stats(times)
            rng.shuffle(times)
            shuffled = compare.stats(times)
            for key, value in first.items():
                if key not in ("episodes50", "longest50", "episode_rate50", "step_p99", "step_max"):
                    self.assertEqual(shuffled[key], value)

if __name__ == "__main__":
    unittest.main()
