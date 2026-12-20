import { memo, useCallback, useMemo, useState } from "react";
import { cmdHint, GENERIC_NAMES, fmtAge, fmtBytes, fmtGrowth, fmtPct, plural } from "../format";
import type { AppGroup, ProcessRow, ProcKey } from "../types";
import type { KillRequest } from "./KillDialog";
import { KillButton, PolicyTag } from "./Kill";
import { processTarget } from "./ProcessesTab";
import { AppIcon } from "./AppIcon";
import { TableCell, TableRow } from "./Table";

type GroupOrder = "mem" | "name" | "count";

const ORDERS: { key: GroupOrder; label: string; title: string }[] = [
  { key: "mem", label: "Память", title: "Больше всего памяти сверху" },
  { key: "name", label: "Имя", title: "По алфавиту — порядок не меняется между обновлениями" },
  { key: "count", label: "Процессы", title: "Больше всего процессов сверху" },
];

interface Props {
  groups: AppGroup[];
  processes: ProcessRow[];
  total: number;
  now: number;
  onKill: (r: KillRequest) => void;
  onOpen: (k: ProcKey) => void;
}

export const AppsTab = memo(function AppsTab({ groups, processes, total, now, onKill, onOpen }: Props) {
  const [open, setOpen] = useState<ReadonlySet<string>>(() => new Set());
  const [order, setOrder] = useState<GroupOrder>("mem");

  const sorted = useMemo(() => {
    const list = [...groups];
    if (order === "name") list.sort((a, b) => a.name.localeCompare(b.name, "ru"));
    else if (order === "count") list.sort((a, b) => b.count - a.count || b.footprint - a.footprint);
    else list.sort((a, b) => b.footprint - a.footprint);
    return list;
  }, [groups, order]);
  const byPid = useMemo(() => {
    const m = new Map<number, ProcessRow>();
    for (const r of processes) m.set(r.pid, r);
    return m;
  }, [processes]);
  // Бандл приложения берём у любого его процесса: имя группы стабильно, exe — путь к .app.
  const exeOf = useMemo(() => {
    const m = new Map<string, string>();
    for (const r of processes) {
      if (r.exe && !m.has(r.app_group)) m.set(r.app_group, r.exe);
    }
    return m;
  }, [processes]);

  const toggle = useCallback((name: string) => {
    setOpen((s) => {
      const next = new Set(s);
      if (next.has(name)) next.delete(name);
      else next.add(name);
      return next;
    });
  }, []);

  return (
    <div className="pane-scroll">
      <div className="apps-head">
        <span className="dim small">
          {groups.length} {plural(groups.length, "приложение", "приложения", "приложений")} · {fmtBytes(total)}
        </span>
        <div className="seg-ctl" role="group" aria-label="Порядок приложений">
          {ORDERS.map((o) => (
            <button key={o.key} className={o.key === order ? "on" : ""} onClick={() => setOrder(o.key)} title={o.title}>
              {o.label}
            </button>
          ))}
        </div>
      </div>
      <div className="groups">
        <div className="group-head group-cols" aria-hidden="true">
          <span />
          <span />
          <span>Приложение</span>
          <span className="dim">Процессы</span>
          <span />
          <span className="num dim">Доля</span>
          <span className="num dim">Память</span>
        </div>
        {sorted.map((g) => (
          <GroupRow
            key={g.name}
            g={g}
            total={total}
            expanded={open.has(g.name)}
            rows={open.has(g.name) ? g.pids : null}
            byPid={byPid}
            exe={exeOf.get(g.name) ?? null}
            now={now}
            onToggle={toggle}
            onKill={onKill}
            onOpen={onOpen}
          />
        ))}
      </div>
    </div>
  );
});

interface RowProps {
  g: AppGroup;
  total: number;
  expanded: boolean;
  rows: number[] | null;
  byPid: Map<number, ProcessRow>;
  exe: string | null;
  now: number;
  onToggle: (name: string) => void;
  onKill: (r: KillRequest) => void;
  onOpen: (k: ProcKey) => void;
}

function GroupRow({ g, total, expanded, rows, byPid, exe, now, onToggle, onKill, onOpen }: RowProps) {
  const share = total ? (g.footprint / total) * 100 : 0;
  const procs = useMemo(() => {
    if (!rows) return null;
    const list: ProcessRow[] = [];
    for (const pid of rows) {
      const r = byPid.get(pid);
      if (r) list.push(r);
    }
    return list.sort((a, b) => (b.footprint ?? b.rss) - (a.footprint ?? a.rss));
  }, [rows, byPid]);

  return (
    <div className={expanded ? "group open" : "group"}>
      <button className="group-head" onClick={() => onToggle(g.name)} aria-expanded={expanded}>
        <span className="chev">{expanded ? "▾" : "▸"}</span>
        <AppIcon name={g.name} exe={exe} />
        <span className="group-name">{g.name}</span>
        <span className="group-count dim">
          {g.count} {plural(g.count, "процесс", "процесса", "процессов")}
        </span>
        <span className="share">
          <span style={{ width: `${Math.min(100, share)}%` }} />
        </span>
        <span className="group-pct dim">{fmtPct(share)} %</span>
        <span className="group-mem">{fmtBytes(g.footprint)}</span>
      </button>
      {procs && (
        <div className="group-procs">
          {procs.map((r) => (
            <TableRow key={r.pid} className="gproc" onClick={() => onOpen(r)}>
              <TableCell num className="dim">
                {r.pid}
              </TableCell>
              <TableCell className="name" title={r.args.join(" ") || r.exe || r.name}>
                {r.name}
                {GENERIC_NAMES.has(r.name) && <span className="dim"> {cmdHint(r.name, r.args)}</span>}
              </TableCell>
              <TableCell num className="strong">
                {fmtBytes(r.footprint ?? r.rss)}
              </TableCell>
              <TableCell num className="dim" title="Рост МБ/мин">
                {fmtGrowth(r.growth_per_min)}
              </TableCell>
              <TableCell num className="dim" title="CPU %">
                {fmtPct(r.cpu_pct)} %
              </TableCell>
              <TableCell num className="dim">
                {fmtAge(r.started_at, now)}
              </TableCell>
              <TableCell>
                <PolicyTag policy={r.policy} />
              </TableCell>
              <TableCell className="act">
                {r.policy.kind !== "protected" && <KillButton target={processTarget(r, "Приложения")} onKill={onKill} />}
              </TableCell>
            </TableRow>
          ))}
          {!procs.length && <div className="dim small">Процессы уже завершились</div>}
        </div>
      )}
    </div>
  );
}
