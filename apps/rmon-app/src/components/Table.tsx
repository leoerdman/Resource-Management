import { memo, type CSSProperties, type ReactNode } from "react";

/**
 * Примитивы таблицы — единая точка поведения (см. `.trow`/`.tcell`/`.thead` в styles.css):
 * разделители, отступы, одна строка с многоточием, числа вправо, залипающая шапка и
 * сортировка. Сетку колонок и высоту строки задаёт класс строки каждой таблицы.
 */

/** Стрелка активного столбца сортировки. */
export function SortArrow({ desc }: { desc: boolean }) {
  return <span className="arrow">{desc ? "▾" : "▴"}</span>;
}

/** Строка таблицы: `role="row"`, ячейки — прямые потомки. */
export const TableRow = memo(function TableRow({
  children,
  className,
  onClick,
  title,
  style,
  "aria-expanded": ariaExpanded,
}: {
  children?: ReactNode;
  className?: string;
  onClick?: () => void;
  title?: string;
  style?: CSSProperties;
  "aria-expanded"?: boolean;
}) {
  return (
    <div className={`trow ${className ?? ""}`} role="row" onClick={onClick} title={title} style={style} aria-expanded={ariaExpanded}>
      {children}
    </div>
  );
});

/** Ячейка: одна строка с многоточием; `num` выравнивает числа вправо. */
export const TableCell = memo(function TableCell({
  children,
  num,
  title,
  className,
}: {
  children?: ReactNode;
  num?: boolean;
  title?: string;
  className?: string;
}) {
  return (
    <div className={`tcell ${num ? "num" : ""} ${className ?? ""}`} role="cell" title={title}>
      {children}
    </div>
  );
});

/** Ячейка шапки: строка-родитель несёт `.thead` (залипание), здесь — только сортировка. */
export function TableHeadCell({
  children,
  num,
  title,
  className,
  sortKey,
  active,
  desc,
  onSort,
}: {
  children?: ReactNode;
  num?: boolean;
  title?: string;
  className?: string;
  sortKey?: string;
  active?: boolean;
  desc?: boolean;
  onSort?: () => void;
}) {
  const sortable = sortKey != null && onSort != null;
  return (
    <div
      role="columnheader"
      className={`tcell ${num ? "num" : ""} ${sortable ? "sortable" : ""} ${active ? "sorted" : ""} ${className ?? ""}`}
      title={title}
      onClick={sortable ? onSort : undefined}
    >
      {children}
      {active && sortable && <SortArrow desc={desc ?? false} />}
    </div>
  );
}