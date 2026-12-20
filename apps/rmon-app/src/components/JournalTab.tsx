import { useCallback, useEffect, useRef, useState } from "react";
import { backend } from "../api";
import { errText, fmtDateTime } from "../format";
import type { JournalEntry } from "../types";

/** Автообновление журнала: чтение файла лога — дешёвое, раз в 5 с достаточно. */
const REFRESH_MS = 5000;

export function JournalTab() {
  const [entries, setEntries] = useState<JournalEntry[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [openIdx, setOpenIdx] = useState<number | null>(null);
  const requestSeq = useRef(0);

  // initial — первая загрузка при входе на вкладку (сбрасывает раскрытую запись);
  // при автообновлении раскрытую запись не трогаем.
  const load = useCallback(async (initial: boolean) => {
    const seq = ++requestSeq.current;
    try {
      const b = await backend();
      const next = await b.readJournal();
      if (seq !== requestSeq.current) return;
      setEntries(next);
      setError(null);
      if (initial) setOpenIdx(null);
    } catch (e) {
      if (seq !== requestSeq.current) return;
      setError(errText(e));
    }
  }, []);

  useEffect(() => {
    load(true);
    const id = setInterval(() => void load(false), REFRESH_MS);
    return () => clearInterval(id);
  }, [load]);

  return (
    <div className="pane-scroll">
      <div className="toolbar">
        <span className="dim small">Действия rmon и события сторожа, новые сверху. Нажмите на строку — исходная запись.</span>
      </div>
      {error && <div className="error pad">Не удалось прочитать журнал: {error}</div>}
      {entries && !entries.length && <div className="empty">Журнал пуст</div>}
      {entries && (
        <ul className="journal">
          {entries.map((e, i) => (
            <li key={`${e.ts}-${e.source}-${i}`} onClick={() => setOpenIdx(openIdx === i ? null : i)}>
              <div className="jline trow">
                <span className="jtime tcell dim">{e.ts != null ? fmtDateTime(e.ts) : "—"}</span>
                <span className={`jsrc tcell src-${e.source}`}>{e.source}</span>
                <span className="jtext tcell">{e.text}</span>
              </div>
              {openIdx === i && <pre className="jraw">{JSON.stringify(e.raw, null, 2)}</pre>}
            </li>
          ))}
        </ul>
      )}
    </div>
  );
}
