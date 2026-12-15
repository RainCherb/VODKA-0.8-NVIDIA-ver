#!/usr/bin/env python3
"""VODKA 0.8: compare PresentMon per-frame CSVs. Offline; standard library only."""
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
NAMES = {
    "frames": "Интервалы", "seconds": "Секунды", "fps": "Средний FPS",
    "low1": "1% low, FPS", "low01": "0,1% low, FPS",
    "p50": "Медиана, мс", "p95": "P95, мс", "p99": "P99, мс",
    "p999": "P99,9, мс", "max": "Максимум, мс",
    "ge50": "Кадры ≥50 мс", "ge100": "Кадры ≥100 мс",
    "rate50": "≥50 мс / мин", "rate100": "≥100 мс / мин",
}
NUM = re.compile(r"[+]?(?:[0-9]+(?:[.,][0-9]*)?|[.,][0-9]+)(?:[eE][+-]?[0-9]+)?")
TYPES = {"", "application", "unknown", "none", "na", "n/a", "not set", "notset", "0", "1"}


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
    groups = {}
    missing = [k for k in ("application", "processid", "swapchainaddress") if k not in cols]
    for row in reader:
        if not row or (len(row) == 1 and not row[0].strip()):
            continue
        if len(row) != len(names):
            raise ValueError(f"Строка {reader.line_num}: число столбцов не совпадает с заголовком.")

        def field(name):
            return row[cols[name]].strip().lower() if name in cols else ""

        if "application" in cols and field("application").replace("\\", "/").split("/")[-1] != "vodka.exe":
            continue
        key = (field("processid"), field("swapchainaddress"))
        group = groups.setdefault(key, {"pid": key[0], "chain": key[1], "ms": [], "invalid": 0, "other": 0})
        if field("frametype") not in TYPES:
            group["other"] += 1
        raw = field(metric.lower())
        value = float(raw.replace(",", ".")) if NUM.fullmatch(raw) else 0
        if 0 < value < math.inf and math.isfinite(1000 / value):
            group["ms"].append(value)
        else:
            group["invalid"] += 1
    streams = sorted(groups.values(), key=lambda s: -len(s["ms"]))
    if not streams:
        raise ValueError("Нет интервалов vodka.exe. Выберите игровой процесс и покадровый CSV.")
    return metric, missing, streams


def stats(times):
    ordered = sorted(times)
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

    g50 = sum(ms >= 50 for ms in ordered)
    g100 = sum(ms >= 100 for ms in ordered)
    return {
        "frames": n, "seconds": total / 1000, "fps": 1000 * n / total,
        "low1": low(100), "low01": low(1000), "p50": median(ordered),
        "p95": percentile(950), "p99": percentile(990),
        "p999": percentile(999) if n >= 1000 else None,
        "max": ordered[-1], "ge50": g50, "ge100": g100,
        "rate50": 60000 * g50 / total, "rate100": 60000 * g100 / total,
    }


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
    return {"metric": metric, "missing": missing, "pid": selected["pid"], "chain": selected["chain"],
            "invalid": selected["invalid"], "metrics": stats(selected["ms"])}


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
    summary = {}
    for key in NAMES:
        a, b = ([r["metrics"][key] for r in runs[i::2]] for i in (0, 1))
        x, y = (median(v) if None not in v else None for v in (a, b))
        summary[key] = {"a": x, "b": y, "delta": y - x if None not in (x, y) else None}
    return {"metric": runs[0]["metric"], "warnings": warnings, "median_of_runs": summary, "runs": runs}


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
              f"пропущено {r['invalid']}, FPS {r['metrics']['fps']:.2f}")
    print(f"{'Показатель':<20} {'A':>12} {'B':>12} {'B минус A':>12}")
    for key, vals in report["median_of_runs"].items():
        cells = ["н/д" if n is None else f"{n:+.2f}" if k == "delta" else f"{n:.2f}" for k, n in vals.items()]
        print(f"{NAMES[key]:<20} " + " ".join(f"{cell:>12}" for cell in cells))
    for warning in report["warnings"]:
        print("! " + warning)
    print("Это интервалы приложения, а не измерение частоты обновления экрана или качества изображения.")


if __name__ == "__main__":
    if getattr(sys.stdout, "reconfigure", None) and not sys.stdout.isatty():
        sys.stdout.reconfigure(encoding="utf-8")
    main()
