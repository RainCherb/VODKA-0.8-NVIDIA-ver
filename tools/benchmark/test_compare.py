"""Local deterministic regression suite; no PresentMon capture or real GPU needed."""
import io
import csv
import json
import random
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

    def test_random_permutation(self):
        rng = random.Random(391)
        for n in (100, 101, 999, 1000, 1001, 4012):
            times = [rng.triangular(2, 90, 8) for _ in range(n)]
            first = compare.stats(times)
            rng.shuffle(times)
            self.assertEqual(compare.stats(times), first)

if __name__ == "__main__":
    unittest.main()
