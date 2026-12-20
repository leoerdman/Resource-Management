import { test } from "node:test";
import assert from "node:assert/strict";
import { synthesizeHistoryReport } from "./mockHistory.ts";

const MB = 1024 * 1024;
const GB = 1024 * MB;
const NOW_MS = 1_800_000_000_000;
const nowS = Math.floor(NOW_MS / 1000);

const groups = Array.from({ length: 8 }, (_, i) => ({
  name: `group-${i}`,
  mem: (500 + i * 180) * MB,
  count: 2 + i,
}));
const processes = Array.from({ length: 18 }, (_, i) => ({
  pid: 1000 + i,
  name: `proc-${i}`,
  group: groups[i % groups.length].name,
  parent: i % 3 ? "launchd" : "zsh",
  cwd: i % 2 ? `/Users/x/project-${i}` : null,
  cmd: `proc-${i} --serve`,
  mem: (120 + i * 90) * MB,
  cpuBase: (i % 7) * 3,
  started_at: nowS - 20 * 3600 - i * 300,
}));
const machine = { totalMemory: 24 * GB, processes, groups };

test("mock history synthesis is bounded, plausible and deterministic", () => {
  for (const hours of [24, 72, 120]) {
    const report = synthesizeHistoryReport(hours, machine, NOW_MS);
    assert.ok(report.points.length >= 144 && report.points.length <= 288, `points ${hours}`);
    assert.ok(report.episodes.length >= 3 && report.episodes.length <= 8, `episodes ${hours}`);
    assert.ok(report.groups.length >= 6 && report.groups.length <= 10, `groups ${hours}`);
    assert.ok(report.processes.length >= 12 && report.processes.length <= 20, `processes ${hours}`);
    assert.ok(report.peaks.length >= 5 && report.peaks.length <= 8, `peaks ${hours}`);
    assert.equal(report.to - report.from, hours * 3600);
    for (const p of report.points) {
      assert.ok(Number.isFinite(p.used_max) && p.used_max > 0);
      assert.ok(Number.isFinite(p.swap_max) && p.swap_max >= 0);
      assert.ok(Number.isFinite(p.compressed_max) && p.compressed_max >= 0);
      assert.ok(p.available_min >= 0 && p.available_min <= 100);
      assert.ok(p.disk_free_min === null || (Number.isFinite(p.disk_free_min) && p.disk_free_min > 0));
    }
    // Старые записи (начало периода) — без диска, свежие — с диском.
    assert.ok(report.points.some((p) => p.disk_free_min === null), `null disk_free_min ${hours}`);
    assert.ok(report.points.some((p) => p.disk_free_min != null), `disk_free_min ${hours}`);
    for (const g of report.groups) {
      assert.ok(g.max_count === null || (Number.isInteger(g.max_count) && g.max_count >= 1));
    }
    for (const p of report.peaks) {
      assert.ok(p.disk_free === null || (Number.isFinite(p.disk_free) && p.disk_free > 0));
    }
    for (const e of report.episodes) {
      assert.ok(e.from >= report.from && e.to <= report.to && e.from <= e.to);
      assert.ok(Number.isInteger(e.samples) && e.samples >= 1);
    }
    // Первый эпизод — разовый всплеск (одна запись).
    assert.equal(report.episodes[0].samples, 1, `single-record episode ${hours}`);
    assert.ok(report.events.length >= 1 && report.events.length <= 14, `events ${hours}`);
    for (const ev of report.events) {
      assert.ok(ev.ts >= report.from && ev.ts <= report.to);
      assert.ok(typeof ev.text === "string" && ev.text.length > 0);
    }
    assert.deepEqual(synthesizeHistoryReport(hours, machine, NOW_MS), report);
  }
});
