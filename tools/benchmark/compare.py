#!/usr/bin/env python3
"""VODKA 0.8.6: compare PresentMon per-frame CSVs. Offline; standard library only."""
import argparse
import csv
import io
import json
import math
import re
import sys
from pathlib import Path
from statistics import median

MAX_BYTES = 64 * 1024 * 1024
FIELDS = ("MsBetweenPresents", "FrameTime", "MsBetweenAppStart")
DISPLAY = ("DisplayedTime", "MsBetweenDisplayChange")
BUSY = {"gpu_busy": "MsGPUBusy", "cpu_busy": "MsCPUBusy"}
NAMES = {
    "frames": "Интервалы",
    "seconds": "Секунды",
    "fps": "Средний FPS",
    "low1": "1% low, FPS",
    "low01": "0,1% low, FPS",
    "p50": "Медиана, мс",
    "p95": "P95, мс",
    "p99": "P99, мс",
    "p999": "P99,9, мс",
    "max": "Максимум, мс",
    "step_p99": "Скачок: P99, мс",
    "step_max": "Скачок: максимум, мс",
    "ge33": "Кадры ≥33,333 мс",
    "ge50": "Кадры ≥50 мс",
    "ge100": "Кадры ≥100 мс",
    "rate33": "≥33,333 мс / мин",
    "rate50": "≥50 мс / мин",
    "rate100": "≥100 мс / мин",
    "episodes50": "Серии ≥50 мс",
    "episode_rate50": "Серии ≥50 мс / мин",
    "longest50": "Длиннейшая серия, мс",
    "time50": "В сериях, мс / мин",
    "display_fps": "Показ: FPS",
    "display_p99": "Показ: P99, мс",
    "display_missing_pct": "Не показаны, %",
    "gpu_busy_p50": "GPU Busy: медиана, мс",
    "gpu_busy_p99": "GPU Busy: P99, мс",
    "cpu_busy_p50": "CPU Busy: медиана, мс",
    "cpu_busy_p99": "CPU Busy: P99, мс",
}
NUM = re.compile(r"[+]?(?:[0-9]+(?:[.,][0-9]*)?|[.,][0-9]+)(?:[eE][+-]?[0-9]+)?")
ZERO = re.compile(r"[+]?(?:0+(?:[.,]0*)?|[.,]0+)(?:[eE][+-]?[0-9]+)?")
TYPES = {"", "application", "unknown", "none", "na", "n/a", "not set", "notset", "0", "1"}


def positive_ms(raw):
    value = float(raw.replace(",", ".")) if NUM.fullmatch(raw) else 0
    return value if 0 < value < 2**53 and math.isfinite(1000 / value) else None


def busy_ms(raw):
    # A measured zero is valid, unlike a missing sample or an underflow.
    # Bound corrupt input to the integer-ms range shared with JavaScript.
    if ZERO.fullmatch(raw):
        return 0.0
    return positive_ms(raw)


def read_streams(path):
    if path.stat().st_size > MAX_BYTES:
        raise ValueError("CSV больше 64 МиБ: сделайте отдельную запись только vodka.exe.")
    data = path.read_bytes()
    text = data.decode("utf-16" if data.startswith((b"\xff\xfe", b"\xfe\xff")) else "utf-8-sig")
    head = text.partition("\n")[0]
    delim = max(",;\t", key=head.count)
    reader = csv.reader(io.StringIO(text, newline=""), delimiter=delim, strict=True)
    names = [c.strip().lower() for c in next(reader, [])]
    if len(set(names)) != len(names):
        raise ValueError("В заголовке повторены названия полей.")
    metric = next((name for name in FIELDS if name.lower() in names), None)
    if metric is None:
        raise ValueError("Нужен покадровый CSV PresentMon с " + ", ".join(FIELDS) + ".")
    cols = {k: i for i, k in enumerate(names)}
    display = next((name for name in DISPLAY if name.lower() in cols), None)
    legacy_dropped = display == "MsBetweenDisplayChange" and "dropped" in cols
    # PresentMon 2.x uses GPUBusy / CPUBusy with FrameTime. Never
    # substitute MsGPUTime, latency, or a percentage for active work.
    busy_cols = {}
    for key, name in BUSY.items():
        if name.lower() in cols:
            busy_cols[key] = name.lower()
        elif metric == "FrameTime" and name[2:].lower() in cols:
            busy_cols[key] = name[2:].lower()
    groups = {}
    missing = [k for k in ("application", "processid", "swapchainaddress") if k not in cols]
    for row in reader:
        if not row or (len(row) == 1 and not row[0].strip()):
            continue
        if len(row) != len(names):
            raise ValueError(f"Строка {reader.line_num}: число столбцов не совпадает с заголовком.")
        if row[0].lstrip("\ufeff").strip().lower() == names[0] and all(
                v.strip().lower() == name for v, name in zip(row[1:], names[1:])):
            raise ValueError("Повторный заголовок CSV. Сравнивайте каждый заезд в отдельном файле.")

        def field(name):
            return row[cols[name]].strip().lower() if name in cols else ""

        if "application" in cols and field("application").replace("\\", "/").split("/")[-1] != "vodka.exe":
            continue
        key = (field("processid"), field("swapchainaddress"))
        if key not in groups:
            groups[key] = {"pid": key[0], "chain": key[1], "ms": [], "breaks": set(),
                           "invalid": 0, "other": 0, "unknown_type": False,
                           "busy": {k: [] for k in busy_cols},
                           "display_metric": display, "display": [] if display else None,
                           "not_shown": 0 if display == "DisplayedTime" or legacy_dropped else None,
                           "display_invalid": 0}
        group = groups[key]
        kind = field("frametype")
        if kind not in TYPES:
            group["other"] += 1
        if kind not in ("application", "1"):
            group["unknown_type"] = True
        value = positive_ms(field(metric.lower()))
        if value is not None:
            group["ms"].append(value)
            for channel, column in busy_cols.items():
                if (duration := busy_ms(field(column))) is not None:
                    group["busy"][channel].append(duration)
        else:
            group["invalid"] += 1
            group["breaks"].add(len(group["ms"]))
        # A display-change interval describes the previous displayed frame.
        # An absent predecessor alone does not establish a dropped frame.
        if display:
            raw = field(display.lower())
            unavailable = raw in ("na", "n/a")
            if legacy_dropped and field("dropped") not in ("0", "1"):
                group["display_invalid"] += 1
            elif legacy_dropped and field("dropped") == "1":
                group["not_shown"] += 1
            elif unavailable and display == "DisplayedTime":
                group["not_shown"] += 1
            elif unavailable or (legacy_dropped and not group["display"] and ZERO.fullmatch(raw)):
                continue
            elif (duration := positive_ms(raw)) is not None:
                group["display"].append(duration)
            else:
                group["display_invalid"] += 1
    streams = sorted(groups.values(), key=lambda s: -len(s["ms"]))
    if not streams:
        raise ValueError("Нет интервалов vodka.exe. Выберите игровой процесс и покадровый CSV.")
    return metric, missing, streams


def stats(times, breaks=()):
    # This calculation must precede sorting. A bad CSV interval breaks a
    # run; a different swapchain interleaved into the same file does not.
    starts = 0
    current = longest = 0.0
    steps = []
    for i, ms in enumerate(times):
        if i and i not in breaks:
            steps.append(abs(ms - times[i - 1]))
        if i in breaks or ms < 50:
            current = 0.0
        if ms >= 50:
            starts += int(current == 0)
            current += ms
            longest = max(longest, current)
    ordered = sorted(times)
    steps.sort()
    n = len(ordered)
    if n < 100:
        raise ValueError("Меньше 100 пригодных интервалов. Запишите более длинный фрагмент.")
    total = math.fsum(ordered)
    if not math.isfinite(total) or not math.isfinite(60000 * n / total):
        raise ValueError("Недопустимый диапазон интервалов.")

    def percentile(k):
        return ordered[(n * k + 999) // 1000 - 1]

    def low(denom):
        count = (n + denom - 1) // denom
        return 1000 * count / math.fsum(ordered[-count:]) if n >= denom else None

    g33 = sum(ms >= 33.333 for ms in ordered)
    g50 = sum(ms >= 50 for ms in ordered)
    g100 = sum(ms >= 100 for ms in ordered)
    return {
        "frames": n, "seconds": total / 1000, "fps": 1000 * n / total,
        "low1": low(100), "low01": low(1000), "p50": median(ordered),
        "p95": percentile(950), "p99": percentile(990),
        "p999": percentile(999) if n >= 1000 else None,
        "step_p99": steps[(len(steps) * 99 + 99) // 100 - 1] if len(steps) >= 100 else None,
        "step_max": steps[-1] if steps else None,
        "max": ordered[-1], "ge33": g33, "ge50": g50, "ge100": g100,
        "rate33": 60000 * g33 / total, "rate50": 60000 * g50 / total, "rate100": 60000 * g100 / total,
        "episodes50": starts, "episode_rate50": 60000 * starts / total, "longest50": longest,
        "time50": math.fsum(ms for ms in ordered if ms >= 50) / total * 60000,
    }


def display_stats(group):
    result = {"display_fps": None, "display_p99": None, "display_missing_pct": None}
    durations = group["display"]
    if durations is None or group["display_invalid"]:
        return result
    skipped = group["not_shown"]
    if skipped is not None:
        result["display_missing_pct"] = 100 * skipped / (len(group["ms"]) + group["invalid"])
    if len(durations) >= 100:
        shown = stats(durations)
        result["display_fps"] = shown["fps"]
        result["display_p99"] = shown["p99"]
    return result


def analyze(path, stream=0):
    metric, missing, streams = read_streams(path)
    if stream < 0 or stream > len(streams) or (not stream and len(streams) > 1):
        choices = "; ".join(
            f"{i}: PID {g['pid']}, цепочка {g['chain']}, {len(g['ms'])} интервалов"
            for i, g in enumerate(streams[:10], 1)
        )
        raise ValueError("Укажите номер игрового потока через --streams: " + choices)
    selected = streams[max(1, stream) - 1]
    if selected["other"]:
        raise ValueError("Обнаружены повторные, сгенерированные или нераспознанные типы кадров. "
                         "Отключите генерацию кадров и повторите запись.")
    metrics = stats(selected["ms"], selected["breaks"])
    metrics.update(display_stats(selected))
    # Keep exactly the same population as the frame intervals. Missing
    # observations during a hitch would otherwise bias the tail down.
    busy_invalid = {}
    for key in BUSY:
        metrics[key + "_p50"] = metrics[key + "_p99"] = None
        if key in selected["busy"]:
            samples = selected["busy"][key]
            busy_invalid[key] = len(selected["ms"]) - len(samples)
            if not busy_invalid[key]:
                ordered = sorted(samples)
                metrics[key + "_p50"] = median(ordered)
                metrics[key + "_p99"] = ordered[(len(ordered) * 99 + 99) // 100 - 1]
    return {"metric": metric, "missing": missing, "pid": selected["pid"], "chain": selected["chain"],
            "invalid": selected["invalid"], "unknown_type": selected["unknown_type"],
            "display_metric": selected["display_metric"], "display_samples": len(selected["display"] or []),
            "display_invalid": selected["display_invalid"], "busy_invalid": busy_invalid, "metrics": metrics}


def summarize(runs):
    if not runs or len(runs) % 2:
        raise ValueError("Передайте пары CSV: A1 B1 [A2 B2 ...].")
    if len({r["metric"] for r in runs}) != 1:
        raise ValueError("Разные показатели времени. Используйте один формат PresentMon во всех записях.")
    warnings = []
    if len(runs) < 6:
        warnings.append("Меньше трёх пар: сравнение предварительное.")
    durations = [r["metrics"]["seconds"] for r in runs]
    if min(durations) < 60:
        warnings.append("Есть запись короче минуты.")
    if max(durations) > min(durations) * 1.05:
        warnings.append("Длительность различается более чем на 5%. Сравните равные участки.")
    if any(r["invalid"] for r in runs):
        warnings.append("Пропущены пустые, нулевые или некорректные интервалы; проверьте исходные записи.")
    if any(r["missing"] for r in runs):
        warnings.append("Не все идентификаторы потока доступны. Убедитесь, что записана только игра.")
    if any(r["metrics"]["frames"] < 1000 for r in runs):
        warnings.append("Для 0,1% low и P99,9 во всех записях нужно от 1000 интервалов.")
    if any(r["unknown_type"] for r in runs):
        warnings.append("FrameType отсутствует или неизвестен. Проверьте вручную, что генерация кадров выключена.")
    display_sources = {r["display_metric"] for r in runs if r["display_metric"]}
    if len(display_sources) > 1:
        warnings.append("Разные источники показа: сводные показатели экрана не сравниваются.")
    if any(r["display_invalid"] for r in runs):
        warnings.append("В данных показа есть некорректные значения. Для этой записи показ не оценивается.")
    if any(r["metrics"]["display_fps"] is None for r in runs):
        warnings.append("Для оценки показа нужно от 100 интервалов DisplayedTime или MsBetweenDisplayChange в каждой записи.")
    for key, name in BUSY.items():
        if any(key in r["busy_invalid"] for r in runs) and any(r["busy_invalid"].get(key) != 0 for r in runs):
            warnings.append(f"{name}: нет столбца или есть пропуски. Для сравнения нужны данные на каждом пригодном интервале.")
    summary, paired = {}, {}
    for key in NAMES:
        if key.startswith("display_") and len(display_sources) > 1:
            summary[key] = {"a": None, "b": None, "delta": None}
            paired[key] = {"deltas": [None] * (len(runs) // 2), "median": None}
            continue
        a, b = ([r["metrics"][key] for r in runs[i::2]] for i in (0, 1))
        x, y = (median(v) if None not in v else None for v in (a, b))
        summary[key] = {"a": x, "b": y, "delta": y - x if None not in (x, y) else None}
        deltas = [v - u if None not in (u, v) else None for u, v in zip(a, b)]
        paired[key] = {"deltas": deltas, "median": median(deltas) if None not in deltas else None}
    if any(summary[k]["delta"] * paired[k]["median"] < 0 for k in ("fps", "low1", "p99", "episode_rate50")):
        warnings.append("Направление изменений по парам и по общим медианам расходится. Сверьте пары и разброс.")
    return {"metric": runs[0]["metric"], "warnings": warnings, "median_of_runs": summary,
            "paired": paired, "runs": runs}


def main():
    parser = argparse.ArgumentParser(description="Сравнить покадровые CSV PresentMon: A1 B1 [A2 B2 ...].")
    parser.add_argument("files", nargs="+", type=Path)
    parser.add_argument("--json", action="store_true", help="Вывести подробности в формате JSON.")
    parser.add_argument("--streams", help="Номера потоков для каждого файла по порядку, например 1,2. 0 = авто.")
    args = parser.parse_args()
    try:
        if len(args.files) % 2:
            raise ValueError("Передайте пары CSV: A1 B1 [A2 B2 ...].")
        picks = [int(s) for s in args.streams.split(",")] if args.streams else [0] * len(args.files)
        if len(picks) != len(args.files):
            raise ValueError("Нужно по одному номеру потока на файл.")
        runs = []
        for path, pick in zip(args.files, picks):
            try:
                runs.append(analyze(path, pick))
            except (OSError, ValueError, csv.Error, ArithmeticError) as exc:
                raise ValueError(f"{path.name}: {exc}") from exc
        report = summarize(runs)
    except ValueError as exc:
        parser.error(str(exc))
    if args.json:
        print(json.dumps(report, allow_nan=False, indent=2))
        return
    print(f"VODKA A/B · {report['metric']} · медианы по сериям · пар: {len(runs)//2}")
    for i, r in enumerate(runs):
        print(f"{'AB'[i%2]}{1+i//2}: PID {r['pid'] or '?'}, цепочка {r['chain'] or '?'}, "
              f"пропущено {r['invalid']}, FPS {r['metrics']['fps']:.2f}, "
              f"показ: {r['display_metric'] or 'н/д'} ({r['display_samples']})")
    print(f"{'Показатель':<22} {'A':>12} {'B':>12} {'B минус A':>12} {'Δ по парам':>12}")
    for key, vals in report["median_of_runs"].items():
        cells = ["н/д" if n is None else f"{n:+.2f}" if k == "delta" else f"{n:.2f}" for k, n in vals.items()]
        paired = report["paired"][key]["median"]
        cells.append("н/д" if paired is None else f"{paired:+.2f}")
        print(f"{NAMES[key]:<22} " + " ".join(f"{cell:>12}" for cell in cells))
    for warning in report["warnings"]:
        print("! " + warning)
    print("Δ по парам = медиана разностей Bᵢ–Aᵢ. Скачок — разница соседних интервалов по модулю.")
    print("Показ рассчитан отдельно от Present. Без DisplayedTime или Dropped доля непоказанных кадров неизвестна.")
    if any(r["busy_invalid"] for r in runs):
        print("Busy: время работы на кадр, не интервал кадра и не загрузка в %. CPU и GPU могут работать параллельно.")


if __name__ == "__main__":
    if getattr(sys.stdout, "reconfigure", None) and not sys.stdout.isatty():
        sys.stdout.reconfigure(encoding="utf-8")
    main()
