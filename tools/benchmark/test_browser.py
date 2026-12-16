"""Optional end-to-end UI test: Playwright Python + Chromium. No network or GPU required."""
from pathlib import Path
import math
import argparse
import json
import random
import tempfile
from playwright.sync_api import sync_playwright
from test_compare import busy, capture, changed, displayed
import compare

HERE = Path(__file__).resolve().parent


def approx(a, b):
    if isinstance(a, dict):
        assert a.keys() == b.keys(), (a, b)
        for k, v in a.items():
            approx(v, b[k])
    elif isinstance(a, list):
        assert len(a) == len(b)
        for i, v in enumerate(a):
            approx(v, b[i])
    elif isinstance(a, (int, float)):
        assert math.isclose(a, b, abs_tol=1e-10, rel_tol=1e-12), (a, b)
    else:
        assert a == b, (a, b)


def check(chromium, tmp):
    def write(name, text, enc="utf-8-sig"):
        file = Path(tmp) / (name + ".csv")
        file.write_bytes(text.encode(enc))
        return file

    a = write("А", capture([20] * 3500 + ["NA", "12,1", 50, 100, 5100]))
    b = write("Б", capture(["16,5"] * 4290, sep=";"), "utf-16")
    c = write("mixed", capture([14] * 2000, extra=[["vodka.exe", 77, "0x9", "Application", 400]]))
    d = write("bad", capture([12] * 999, "FrameTime"))
    e = write("gen", capture([13] * 500, extra=[["vodka.exe", 42, "0x1", "Repeated", 20]]))
    with sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True, executable_path=chromium)
        page = browser.new_page(viewport={"width": 950, "height": 1200}, accept_downloads=True)
        page.set_default_timeout(5000)
        errors, network = [], []
        page.on("pageerror", lambda err: errors.append(str(err)))
        page.on("request", lambda req: network.append(req.url) if req.url.startswith("http") else None)
        page.goto((HERE / "Compare-Frames.html").as_uri())
        page.set_input_files("#a", a)
        page.set_input_files("#b", b)
        try:
            page.locator("#results").wait_for(state="visible")
        except Exception as exc:
            raise AssertionError((errors, page.locator("#status").text_content())) from exc
        assert page.locator("#metrics tr").count() == len(compare.NAMES)
        reference = compare.summarize([compare.analyze(a), compare.analyze(b)])
        approx(reference, page.evaluate("report"))
        with page.expect_download() as grab:
            page.locator("#save").click()
        approx(reference, json.loads(grab.value.path().read_bytes()))
        print("OK: UTF-8 / UTF-16, mixed separator CSV and JSON download")
        page.set_input_files("#b", c)
        page.locator("#bChoices select").wait_for()
        assert page.locator("#results").is_hidden()
        page.locator("#bChoices select").select_option("0")
        page.locator("#results").wait_for(state="visible")
        approx(compare.summarize([compare.analyze(a), compare.analyze(c, 1)]), page.evaluate("report"))
        print("OK: multiple PID and swapchain, no automatic merging")
        page.set_input_files("#b", d)
        page.locator("#status").filter(has_text="Разные показатели").wait_for()
        assert page.locator("#results").is_hidden()
        page.set_input_files("#b", e)
        page.locator("#status").filter(has_text="сгенерированные").wait_for()
        assert page.locator("#results").is_hidden()
        print("OK: reject mismatched metrics and generated frames")
        page.set_input_files("#a", [a, b, a])
        page.set_input_files("#b", [b, a, b])
        page.locator("#results").wait_for(state="visible")
        approx(compare.summarize([compare.analyze(p) for p in (a, b, b, a, a, b)]), page.evaluate("report"))
        print("OK: multi-run medians and paired deltas")
        g = write("joined", displayed([(80, 80)] * 4 + [(10, 20), (10, "NA")] * 120))
        h = write("separate", displayed(([(80, 80)] + [(10, 20), (10, "NA")] * 30) * 4))
        page.set_input_files("#a", g)
        page.set_input_files("#b", h)
        page.locator("#results").wait_for(state="visible")
        reference = compare.summarize([compare.analyze(g), compare.analyze(h)])
        approx(reference, page.evaluate("report"))
        assert page.evaluate("report.paired.episodes50.median") == 3
        assert "Δ по парам" in page.locator("thead").inner_text()
        assert "320" in page.locator("#details").inner_text()
        assert "FrameType" in page.locator("#warn").inner_text()
        print("OK: grouped hitches, displayed/NA split and missing FrameType warning")
        for extra in ("oops", "NA", "0"):
            raw = displayed([(10, 20)] * 150 + [(80, extra), ("NA", 20), (50, 20)])
            tmpfile = write("discontinuity", raw)
            approx(compare.analyze(tmpfile), page.evaluate("(txt)=>analyze(parse(txt), 0)", raw))
        print("OK: bad row splits clusters; no fabricated display estimates")
        for raw in [changed([(10, "NA"), (10, 20)] * 101),
                    changed([(10, 20)] * 100 + [(90, "bad")]),
                    "msBetweenPresents,msBetweenDisplayChange,Dropped\n10,0,0\n" + "10,20,0\n10,0,1\n" * 100,
                    capture([10] * 100 + ["NA"] + [90] * 100),
                    capture([10, 90] * 100)]:
            file = write("modern", raw)
            approx(compare.analyze(file), page.evaluate("(txt)=>analyze(parse(txt), 0)", raw))
        modern = write("latest", changed([(10, 20)] * 120))
        page.set_input_files("#a", modern)
        page.locator("#warn").filter(has_text="источники показа").wait_for()
        approx(compare.summarize([compare.analyze(modern), compare.analyze(h)]), page.evaluate("report"))
        assert "MsBetweenDisplayChange" in page.locator("#details").inner_text()
        page.set_input_files("#a", write("merged", capture([10] * 110) * 2))
        page.locator("#status").filter(has_text="Повторный заголовок").wait_for()
        assert page.locator("#results").is_hidden()
        print("OK: display-change format, legacy dropped, chronological jumps and merged captures")
        x = write("activity-A", busy([(20, "12,5", "1.5e1")] * 100 + [("NA", "NA", -1)]))
        y = write("activity-B", busy([(20, 10, 4)] * 100 + [(55, "0.00", "NA")]))
        page.set_input_files("#a", x)
        page.set_input_files("#b", y)
        page.locator("#warn").filter(has_text="MsCPUBusy").wait_for()
        reference = compare.summarize([compare.analyze(x), compare.analyze(y)])
        approx(reference, page.evaluate("report"))
        row = page.locator("#metrics tr").filter(has_text="GPU Busy: медиана")
        assert "-2,5" in row.inner_text()
        assert row.locator(".good, .bad").count() == 0
        assert "н/д" in page.locator("#metrics tr").filter(has_text="CPU Busy: P99").inner_text()
        with page.expect_download() as grab:
            page.locator("#save").click()
        approx(reference, json.loads(grab.value.path().read_bytes()))
        for raw in ["FrameTime,GPUBusy,CPUBusy\n" + "50,22,10\n" * 101,
                    busy([(20, bad, "1e-500") for bad in ("1e309", "NA", "", "inf", "2%", -2)] * 20)]:
            tmpfile = write("busy", raw)
            approx(compare.analyze(tmpfile), page.evaluate("(txt)=>analyze(parse(txt), 0)", raw))
        print("OK: independent CPU/GPU busy metrics, invalid data, 2.x and JSON parity")
        rng = random.Random(4200)
        for n in (100, 101, 991, 999, 1000, 1001, 2000, 3017, 9191):
            values = [rng.triangular(3, 150, 8) for _ in range(n)]
            approx(compare.stats(values), page.evaluate("(values)=>stats(values)", values))
        print("OK: nine seeded random distributions, parity with CLI")
        assert not errors and not network, (errors, network)
        page.set_viewport_size({"width": 380, "height": 740})
        assert page.evaluate("document.documentElement.scrollWidth <= innerWidth")
        print("OK: no network or errors, 380px view")
        browser.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--chromium", help="Path to installed Chrome/Chromium")
    with tempfile.TemporaryDirectory() as tmp:
        check(parser.parse_args().chromium, tmp)
