import { mulberry32 } from "./random.ts";
import type { HistoryEpisode, HistoryEvent, HistoryGroup, HistoryPeak, HistoryProcess, HistoryReport, HistorySample, Pressure } from "./types";

const MB = 1024 * 1024;
const GB = 1024 * MB;

export interface HistoryProcSeed {
  pid: number;
  name: string;
  group: string;
  parent: string | null;
  cwd: string | null;
  cmd: string;
  mem: number;
  cpuBase: number;
  started_at: number;
}

export interface HistoryGroupSeed {
  name: string;
  mem: number;
  count: number;
}

export interface MockHistoryMachine {
  totalMemory: number;
  processes: HistoryProcSeed[];
  groups: HistoryGroupSeed[];
}

export function synthesizeHistoryReport(hours: number, machine: MockHistoryMachine, nowMs = Date.now()): HistoryReport {
  const hrs = Number.isFinite(hours) ? Math.max(1, Math.min(120, Math.round(hours))) : 24;
  const end = Math.floor(nowMs / 1000);

  const span = hrs * 3600;
  const from = end - span;
  // Диск в ленту стали писать позже: записи до этой отметки — «старые», без диска и счётчиков.
  const diskFrom = from + span * 0.2;
  const pointCount = Math.max(144, Math.min(288, Math.round(hrs * 2)));
  const step = span / (pointCount - 1);
  const hrnd = mulberry32((0x9f3a7c15 ^ Math.imul(hrs, 0x45d9f3b)) >>> 0);
  const rb = (lo: number, hi: number) => lo + hrnd() * (hi - lo);
  const clamp = (v: number, lo: number, hi: number) => Math.max(lo, Math.min(hi, v));

  const episodeCount = 4 + Math.floor(hrnd() * 4);
  const plans = Array.from({ length: episodeCount }, (_, i) => {
    const critical = hrnd() < 0.38;
    const centerFrac = clamp((i + 0.5 + rb(-0.22, 0.22)) / episodeCount, 0.06, 0.94);
    const duration = Math.min((span / episodeCount) * 0.68, rb(25 * 60, 2.5 * 3600));
    return {
      center: from + span * centerFrac,
      duration,
      severity: critical ? rb(0.34, 0.5) : rb(0.22, 0.34),
      procIndex: Math.floor(hrnd() * machine.processes.length),
    };
  }).sort((a, b) => a.center - b.center);

  const points: HistorySample[] = [];
  for (let i = 0; i < pointCount; i++) {
    const t = from + step * i;
    let heat = 0;
    let hotPlan: (typeof plans)[number] | null = null;
    for (const ep of plans) {
      const half = ep.duration / 2;
      const dist = Math.abs(t - ep.center);
      if (dist >= half) continue;
      const shape = Math.sin(((1 - dist / half) * Math.PI) / 2);
      const v = ep.severity * shape;
      if (v > heat) {
        heat = v;
        hotPlan = ep;
      }
    }
    const base = 0.48 + Math.sin(t / 21600 + hrs * 0.37) * 0.07 + Math.sin(t / 5100 + 1.9) * 0.035;
    const level = clamp(base + heat + rb(-0.018, 0.018), 0.18, 1.04);
    const pressure: Pressure = level >= 0.82 ? "critical" : level >= 0.64 ? "warning" : "normal";
    const seed =
      hotPlan && hrnd() < 0.72
        ? machine.processes[hotPlan.procIndex]
        : machine.processes[Math.floor(hrnd() * machine.processes.length)];
    const used = Math.round(machine.totalMemory * (0.5 + level * 0.36) + rb(-90, 90) * MB);
    const swap = Math.max(0, Math.round((3.1 + Math.max(0, level - 0.38) * 13.5) * GB + rb(-160, 160) * MB));
    const compressed = Math.round((2.8 + level * 5.2) * GB + rb(-100, 100) * MB);
    points.push({
      t: Math.round(t),
      used_max: used,
      used_avg: Math.round(used * rb(0.91, 0.97)),
      swap_max: swap,
      compressed_max: compressed,
      available_min: Math.round(clamp(62 - level * 64 + rb(-2, 2), 2, 62)),
      pressure,
      disk_free_min: t < diskFrom ? null : Math.round((104 + Math.sin(t / 43200 + hrs) * 18 + rb(-2, 2)) * GB),
      top_name: seed?.name ?? null,
      top_group: seed?.group ?? null,
      top_mem: seed ? Math.round(seed.mem * clamp(0.72 + level * 0.42, 0.75, 1.25)) : 0,
    });
  }

  const records = Math.floor(span / 2);
  const episodes: HistoryEpisode[] = plans.map((ep) => {
    const epFrom = ep.center - ep.duration / 2;
    const epTo = ep.center + ep.duration / 2;
    const inside = points.filter((p) => p.t >= epFrom && p.t <= epTo);
    const peak = inside.reduce((a, p) => (p.used_max > a.used_max ? p : a), inside[0] ?? points[0]);
    const pressure: Pressure = inside.some((p) => p.pressure === "critical")
      ? "critical"
      : inside.some((p) => p.pressure === "warning")
        ? "warning"
        : peak.pressure;
    const visibleFrom = Math.max(epFrom, from);
    const visibleTo = Math.min(epTo, end);
    return {
      from: Math.round(visibleFrom),
      to: Math.round(visibleTo),
      pressure,
      zone: pressure === "critical" ? "red" : pressure === "warning" ? "yellow" : null,
      peak_used: peak.used_max,
      peak_swap: peak.swap_max,
      peak_available: Math.min(...inside.map((p) => p.available_min), peak.available_min),
      peak_ts: peak.t,
      top_name: peak.top_name,
      top_mem: peak.top_mem,
      samples: Math.max(1, Math.round((visibleTo - visibleFrom) / 2)),
    };
  });
  // Первый эпизод — разовый всплеск: одна запись ленты (бывает при коротком прогоне).
  if (episodes.length) episodes[0] = { ...episodes[0], from: episodes[0].to, samples: 1 };

  const groups: HistoryGroup[] = machine.groups.map((g) => {
    const peakMem = Math.round(g.mem * rb(0.86, 1.22));
    const peakTs = Math.round(from + span * rb(0.08, 0.98));
    return {
      name: g.name,
      peak_mem: peakMem,
      peak_ts: peakTs,
      avg_mem: Math.round(peakMem * rb(0.58, 0.78)),
      max_count: peakTs < diskFrom ? null : Math.max(1, Math.round(g.count * rb(0.78, 1.12))),
      samples: Math.max(1, Math.round(records * rb(0.42, 0.96))),
    };
  }).sort((a, b) => b.peak_mem - a.peak_mem);

  const procCount = Math.min(machine.processes.length, 12 + Math.floor(hrnd() * 7));
  const processes: HistoryProcess[] = machine.processes.slice(0, procCount)
    .map((p) => {
      const first = Math.min(p.started_at, Math.round(from + span * rb(0, 0.5)));
      return {
        pid: p.pid,
        name: p.name,
        group: p.group,
        parent: p.parent,
        cwd: p.cwd,
        cmd: p.cmd,
        peak_mem: Math.round(p.mem * rb(1.04, 1.62)),
        peak_ts: Math.round(Math.max(first, from + span * rb(0.08, 0.98))),
        max_cpu: Math.round(clamp(p.cpuBase + rb(2, 72), 0.2, 180) * 10) / 10,
        samples: Math.max(1, Math.round(records * rb(0.08, 0.9))),
        first_ts: first,
      };
    })
    .sort((a, b) => b.peak_mem - a.peak_mem);

  const peakCount = 5 + Math.floor(hrnd() * 4);
  const byLoad = points.map((p, i) => ({ p, i })).sort((a, b) => b.p.used_max - a.p.used_max);
  const peakIdx: number[] = [];
  for (const item of byLoad) {
    if (peakIdx.length >= peakCount) break;
    if (peakIdx.every((i) => Math.abs(i - item.i) >= Math.max(4, Math.floor(pointCount / (peakCount * 2))))) peakIdx.push(item.i);
  }
  for (const item of byLoad) {
    if (peakIdx.length >= peakCount) break;
    if (!peakIdx.includes(item.i)) peakIdx.push(item.i);
  }
  const seedByKey = new Map(machine.processes.map((p) => [`${p.group}\0${p.name}`, p]));
  const peaks: HistoryPeak[] = peakIdx
    .sort((a, b) => a - b)
    .map((i) => {
      const p = points[i];
      const seed = p.top_group && p.top_name ? seedByKey.get(`${p.top_group}\0${p.top_name}`) : undefined;
      return {
        ts: p.t,
        pressure: p.pressure,
        zone: p.pressure === "critical" ? "red" : p.pressure === "warning" ? "yellow" : null,
        used: p.used_max,
        swap_used: p.swap_max,
        compressed: p.compressed_max,
        available_pct: p.available_min,
        disk_free: p.disk_free_min,
        top_name: p.top_name,
        top_group: p.top_group,
        top_mem: p.top_mem,
        top_cmd: seed?.cmd ?? "",
      };
    });

  const events: HistoryEvent[] = machine.processes
    .slice(0, Math.min(14, machine.processes.length))
    .map((p) => ({
      ts: Math.round(from + span * rb(0.02, 0.98)),
      text: `появился «${p.name}» (pid ${p.pid})`,
    }))
    .sort((a, b) => a.ts - b.ts);

  const report: HistoryReport = {
    from,
    to: end,
    records,
    generated_at: end,
    points,
    episodes,
    groups,
    processes,
    peaks,
    events,
  };
  return report;
}
