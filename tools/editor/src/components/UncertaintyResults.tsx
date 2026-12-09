import { useMemo, useState } from "react";
import ReactEChartsCore from "echarts-for-react/lib/core";
import * as echarts from "echarts/core";
import { BarChart, CustomChart, LineChart, ScatterChart } from "echarts/charts";
import { GridComponent, LegendComponent, MarkLineComponent, TooltipComponent } from "echarts/components";
import type { EChartsCoreOption } from "echarts/core";
import type { CustomSeriesRenderItemAPI, CustomSeriesRenderItemParams } from "echarts";
import { CanvasRenderer } from "echarts/renderers";
import {
  ecdf,
  histogram,
  liveOutputs,
  percentile,
  spearmanBars,
  statisticRuns,
  summaryMeta,
  tornadoBars,
} from "../lib/uncertain";
import type { RunRow, UncertaintyRuns, UncertaintySummary } from "../lib/uncertain";

echarts.use([
  BarChart,
  CustomChart,
  LineChart,
  ScatterChart,
  GridComponent,
  LegendComponent,
  MarkLineComponent,
  TooltipComponent,
  CanvasRenderer,
]);

type Colors = ReturnType<typeof themeColors>;

/** Chart colours from the editor's theme variables, so the charts follow the theme. */
function themeColors() {
  const cs = getComputedStyle(document.documentElement);
  const v = (name: string, fallback: string) => cs.getPropertyValue(name).trim() || fallback;
  return {
    text: v("--text-primary", "#c0caf5"),
    secondary: v("--text-secondary", "#9aa5ce"),
    border: v("--border", "#2f3146"),
    panel: v("--bg-secondary", "#1f2033"),
    accent: v("--accent", "#7aa2f7"),
    low: v("--cyan", "#7dcfff"),
    high: v("--orange", "#ff9e64"),
    percentile: v("--magenta", "#bb9af7"),
    median: v("--green", "#9ece6a"),
  };
}

function fmtNum(v: number): string {
  if (!Number.isFinite(v)) return "";
  return Math.abs(v) >= 100 ? v.toFixed(1) : Number(v.toPrecision(4)).toString();
}

function baseOption(c: Colors): EChartsCoreOption {
  return {
    backgroundColor: "transparent",
    animation: false,
    textStyle: { color: c.text, fontFamily: "inherit" },
    tooltip: {
      backgroundColor: c.panel,
      borderColor: c.border,
      textStyle: { color: c.text, fontSize: 12 },
    },
  };
}

function valueAxis(c: Colors, name: string, extra: Record<string, unknown> = {}) {
  const { axisLabelEnds, ...rest } = extra;
  const hideEnds = axisLabelEnds === false ? { showMinLabel: false, showMaxLabel: false } : {};
  return {
    type: "value",
    name,
    nameLocation: "middle",
    nameGap: 28,
    nameTextStyle: { color: c.secondary },
    axisLabel: { color: c.secondary, hideOverlap: true, ...hideEnds },
    axisLine: { show: true, lineStyle: { color: c.border } },
    splitLine: { lineStyle: { color: c.border, type: "dashed" } },
    ...rest,
  };
}

function categoryAxis(c: Colors, data: string[]) {
  return {
    type: "category",
    data,
    axisLabel: { color: c.text, width: 190, overflow: "truncate" },
    axisLine: { lineStyle: { color: c.border } },
    axisTick: { show: false },
  };
}

/**
 * Axis limits that include every value, padded a little. The padded ends
 * aren't round numbers, so their tick labels are hidden.
 */
function paddedRange(values: number[]) {
  const lo = Math.min(...values);
  const hi = Math.max(...values);
  const pad = (hi - lo) * 0.06 || Math.abs(lo) * 0.01 || 1;
  return { min: lo - pad, max: hi + pad, axisLabelEnds: false };
}

interface MarkerLine {
  label: string;
  value: number;
  color: string;
  solid?: boolean;
  /** Label position on the line; default: top for dashed lines, inside the bottom for solid ones. */
  position?: string;
}

/** Vertical marker lines (base value and percentiles) for a value x axis. */
function markers(lines: MarkerLine[]) {
  return {
    silent: true,
    symbol: "none",
    data: lines
      .filter((l) => Number.isFinite(l.value))
      .map((l) => ({
        xAxis: l.value,
        lineStyle: { color: l.color, type: l.solid ? "solid" : "dashed", width: l.solid ? 2 : 1.5 },
        label: {
          formatter: l.label,
          color: l.color,
          position: l.position ?? (l.solid ? "insideStartTop" : "end"),
          fontSize: 11,
        },
      })),
  };
}

function Chart({ option, height }: { option: EChartsCoreOption; height: number }) {
  return (
    <ReactEChartsCore echarts={echarts} option={option} style={{ width: "100%", height }} notMerge lazyUpdate />
  );
}

interface ResultsProps {
  summary: UncertaintySummary | null;
  runs: UncertaintyRuns | null;
}

/** Charts and the per-run table of the latest analysis. */
export function UncertaintyResults({ summary, runs }: ResultsProps) {
  const colors = useMemo(() => themeColors(), []);
  const mode = (summary && summaryMeta(summary, "Mode")) ?? "oat";
  const live = useMemo(() => (runs ? liveOutputs(runs) : []), [runs]);
  const outputNames = runs ? live.map((k) => runs.outputNames[k]) : [];
  const [outputChoice, setOutputChoice] = useState("Total Site Energy [kWh]");
  const output = outputNames.includes(outputChoice) ? outputChoice : (outputNames[0] ?? "");
  const outIdx = runs ? runs.outputNames.indexOf(output) : -1;
  const [inputChoice, setInputChoice] = useState(0);
  const inputIdx = runs && inputChoice < runs.inputNames.length ? inputChoice : 0;

  if (!summary && !runs) {
    return <p className="hint">No analysis results for this model yet. Press Run Analysis to start one.</p>;
  }
  const okRuns = runs?.rows.filter((r) => r.ok) ?? [];
  const failed = runs?.rows.filter((r) => !r.ok) ?? [];
  const status = summary ? summaryMeta(summary, "Status") : undefined;
  const planned = summary ? summaryMeta(summary, "Runs planned") : undefined;

  return (
    <>
      {summary && <p className="hint">{summary.meta.map(([k, v]) => `${k}: ${v}`).join(" · ")}</p>}
      {status === "in progress" && (
        <p className="uncertainty-banner">
          In progress: {okRuns.length} of {planned} runs finished. The charts update as runs finish.
        </p>
      )}
      {status === "stopped early" && (
        <p className="uncertainty-banner">
          Stopped early: {okRuns.length} runs finished
          {planned && planned !== "until cancelled" ? ` of ${planned} planned` : ""}. The charts and statistics use the
          finished runs.
        </p>
      )}
      {failed.length > 0 && (
        <p className="uncertainty-banner uncertainty-banner-error">
          {failed.length === 1
            ? "1 run failed; it is flagged in the run table and left out of the charts."
            : `${failed.length} runs failed; they are flagged in the run table and left out of the charts.`}
        </p>
      )}
      {okRuns.length === 0 ? (
        <p className="hint">No finished runs yet.</p>
      ) : (
        runs && (
          <>
            <div className="uncertainty-chart-controls">
              <label>
                Output
                <select className="field-select" value={output} onChange={(e) => setOutputChoice(e.target.value)}>
                  {outputNames.map((o) => (
                    <option key={o} value={o}>
                      {o}
                    </option>
                  ))}
                </select>
              </label>
            </div>
            <div className="uncertainty-charts">
              <RankingChart summary={summary} mode={mode} output={output} colors={colors} />
              <DistributionCharts runs={runs} mode={mode} outIdx={outIdx} output={output} colors={colors} />
              <ScatterCard
                runs={runs}
                mode={mode}
                inputIdx={inputIdx}
                onInput={setInputChoice}
                outIdx={outIdx}
                output={output}
                colors={colors}
              />
            </div>
          </>
        )
      )}
      {summary?.statistics && (
        <details className="uncertainty-details" open>
          <summary>Statistics</summary>
          <ResultTable table={summary.statistics} />
        </details>
      )}
      {runs && runs.rows.length > 0 && <RunTable runs={runs} live={live} />}
    </>
  );
}

function ChartCard({ title, note, children }: { title: string; note?: string; children: React.ReactNode }) {
  return (
    <div className="uncertainty-chart">
      <h4>{title}</h4>
      {note && <p className="hint">{note}</p>}
      {children}
    </div>
  );
}

/** Tornado (one-at-a-time swing, factorial main effect) or Spearman bars (Latin hypercube). */
function RankingChart({
  summary,
  mode,
  output,
  colors: c,
}: {
  summary: UncertaintySummary | null;
  mode: string;
  output: string;
  colors: Colors;
}) {
  const ranking = summary?.ranking;
  const base = Number(summary?.statistics?.rows.find((r) => r[0] === output)?.[1]);
  const option = useMemo(() => {
    if (!ranking) return null;
    if (mode === "lhs") {
      const bars = spearmanBars(ranking, output).reverse();
      if (bars.length === 0) return null;
      return {
        ...baseOption(c),
        grid: { left: 200, right: 50, top: 10, bottom: 40 },
        tooltip: { ...(baseOption(c).tooltip as object), trigger: "axis", axisPointer: { type: "shadow" } },
        xAxis: valueAxis(c, "Spearman rank correlation", { min: -1, max: 1 }),
        yAxis: categoryAxis(
          c,
          bars.map((b) => b.input),
        ),
        series: [
          {
            type: "bar",
            barWidth: "55%",
            data: bars.map((b) => ({ value: b.rho, itemStyle: { color: b.rho >= 0 ? c.high : c.low } })),
            label: {
              show: true,
              position: "right",
              color: c.text,
              formatter: (p: { value: number }) => p.value.toFixed(2),
            },
          },
        ],
      };
    }
    const bars = tornadoBars(ranking, output).reverse();
    if (bars.length === 0 || !Number.isFinite(base)) return null;
    const range = paddedRange([base, ...bars.flatMap((b) => [b.atMin, b.atMax])]);
    // Each input's band holds two bars from the base value: at min (top) and at max (bottom).
    const half = (which: 0 | 1) => (_params: CustomSeriesRenderItemParams, api: CustomSeriesRenderItemAPI) => {
      const cat = api.value(0) as number;
      const start = api.coord([base, cat]);
      const end = api.coord([api.value(1) as number, cat]);
      const band = (api.size?.([0, 1]) as number[])[1] * 0.72;
      return {
        type: "rect",
        shape: {
          x: Math.min(start[0], end[0]),
          y: start[1] - band / 2 + which * (band / 2),
          width: Math.max(1, Math.abs(end[0] - start[0])),
          height: band / 2 - 1,
        },
        style: api.style(),
      };
    };
    const label = mode === "factorial" ? "Mean with input at" : "Input at";
    const series = (which: 0 | 1) => ({
      type: "custom",
      name: `${label} ${which === 0 ? "min" : "max"}`,
      renderItem: half(which),
      encode: { x: 1, y: 0 },
      itemStyle: { color: which === 0 ? c.low : c.high },
      data: bars.map((b, i) => [i, which === 0 ? b.atMin : b.atMax]),
      ...(which === 0 ? { markLine: markers([{ label: `Base ${fmtNum(base)}`, value: base, color: c.text, solid: true, position: "end" }]) } : {}),
    });
    return {
      ...baseOption(c),
      grid: { left: 200, right: 30, top: 48, bottom: 40 },
      legend: { top: 0, textStyle: { color: c.text } },
      tooltip: {
        ...(baseOption(c).tooltip as object),
        trigger: "item",
        formatter: (p: { seriesName: string; value: number[] }) => {
          const b = bars[p.value[0]];
          const v = p.value[1];
          const d = v - base;
          return `${b.input}<br/>${p.seriesName}: ${fmtNum(v)} (${d >= 0 ? "+" : ""}${fmtNum(d)})`;
        },
      },
      xAxis: valueAxis(c, output, range),
      yAxis: categoryAxis(
        c,
        bars.map((b) => b.input),
      ),
      series: [series(0), series(1)],
    };
  }, [ranking, mode, output, base, c]);

  const title =
    mode === "lhs"
      ? "Input ranking: Spearman rank correlation"
      : mode === "factorial"
        ? "Input ranking: factorial main effect"
        : "Input ranking: one-at-a-time swing";
  const nBars = ranking?.rows.filter((r) => r[0] === output).length ?? 0;
  return (
    <ChartCard
      title={title}
      note={
        mode === "lhs"
          ? "How strongly each input's rank order follows the output's: +1 rises with it, −1 falls with it."
          : mode === "factorial"
            ? "Mean output over every run with the input at its min and at its max, about the base run."
            : "Output with each input at its min and at its max, the others at base."
      }
    >
      {option ? (
        <Chart option={option} height={84 + 34 * nBars} />
      ) : (
        <p className="hint">No ranking for this output yet.</p>
      )}
    </ChartCard>
  );
}

/** Histogram and cumulative distribution of the output over the runs the statistics describe. */
function DistributionCharts({
  runs,
  mode,
  outIdx,
  output,
  colors: c,
}: {
  runs: UncertaintyRuns;
  mode: string;
  outIdx: number;
  output: string;
  colors: Colors;
}) {
  const options = useMemo(() => {
    const ys = statisticRuns(runs, mode).map((r) => r.outputs[outIdx]);
    if (ys.length === 0) return null;
    const base = runs.rows.find((r) => r.isBase && r.ok)?.outputs[outIdx] ?? NaN;
    const lines: MarkerLine[] = [
      { label: "P5", value: percentile(ys, 5), color: c.percentile },
      { label: "P50", value: percentile(ys, 50), color: c.median },
      { label: "P95", value: percentile(ys, 95), color: c.percentile },
      { label: "Base", value: base, color: c.text, solid: true },
    ];
    const bins = histogram(ys);
    const range = paddedRange([...ys, ...(Number.isFinite(base) ? [base] : [])]);
    const tooltip = baseOption(c).tooltip as object;
    const hist = {
      ...baseOption(c),
      grid: { left: 50, right: 20, top: 24, bottom: 40 },
      tooltip: {
        ...tooltip,
        trigger: "item",
        formatter: (p: { value: number[] }) =>
          `${fmtNum(p.value[0])} – ${fmtNum(p.value[1])}<br/>${p.value[2]} run${p.value[2] === 1 ? "" : "s"}`,
      },
      xAxis: valueAxis(c, output, range),
      yAxis: valueAxis(c, "Runs", { minInterval: 1, nameGap: 30 }),
      series: [
        {
          type: "custom",
          renderItem: (_params: CustomSeriesRenderItemParams, api: CustomSeriesRenderItemAPI) => {
            const lo = api.coord([api.value(0) as number, 0]);
            const hi = api.coord([api.value(1) as number, api.value(2) as number]);
            const w = hi[0] - lo[0];
            return {
              type: "rect",
              shape: { x: lo[0] + (w > 3 ? 1 : 0), y: hi[1], width: Math.max(1, w > 3 ? w - 2 : w), height: lo[1] - hi[1] },
              style: api.style(),
            };
          },
          encode: { x: [0, 1], y: 2 },
          itemStyle: { color: c.accent, opacity: 0.85 },
          data: bins.map((b) => [b.lo, b.hi, b.count]),
          markLine: markers(lines),
        },
      ],
    };
    const points = ecdf(ys);
    const cdf = {
      ...baseOption(c),
      grid: { left: 50, right: 20, top: 24, bottom: 40 },
      tooltip: {
        ...tooltip,
        trigger: "axis",
        formatter: (ps: { value: number[] }[]) =>
          ps.length ? `${fmtNum(ps[0].value[0])}<br/>${(ps[0].value[1] * 100).toFixed(0)}% of runs at or below` : "",
      },
      xAxis: valueAxis(c, output, range),
      yAxis: valueAxis(c, "Fraction of runs", {
        min: 0,
        max: 1,
        nameGap: 34,
        axisLabel: { color: c.secondary, formatter: (v: number) => `${Math.round(v * 100)}%` },
      }),
      series: [
        {
          type: "line",
          step: "end",
          showSymbol: false,
          lineStyle: { color: c.accent, width: 2 },
          data: [[points[0][0], 0], ...points],
          markLine: markers(lines),
        },
      ],
    };
    return { hist, cdf, n: ys.length };
  }, [runs, mode, outIdx, output, c]);

  if (mode === "oat") {
    return (
      <ChartCard title="Distribution">
        <p className="hint">
          One-at-a-time runs are a screening design, not a sample, so they have no distribution. Use Latin hypercube
          (or full factorial) for a histogram and cumulative distribution.
        </p>
      </ChartCard>
    );
  }
  const note =
    mode === "factorial"
      ? "Over the min / base / max grid points: the shape describes the grid, not probabilities."
      : "Over the Latin hypercube samples (the base run is marked, not counted).";
  return (
    <>
      <ChartCard title={`Histogram (${options?.n ?? 0} runs)`} note={note}>
        {options ? <Chart option={options.hist} height={260} /> : <p className="hint">No runs.</p>}
      </ChartCard>
      <ChartCard title="Cumulative distribution" note="Fraction of runs at or below each value.">
        {options ? <Chart option={options.cdf} height={260} /> : <p className="hint">No runs.</p>}
      </ChartCard>
    </>
  );
}

/** Scatter of one input against the output. */
function ScatterCard({
  runs,
  mode,
  inputIdx,
  onInput,
  outIdx,
  output,
  colors: c,
}: {
  runs: UncertaintyRuns;
  mode: string;
  inputIdx: number;
  onInput: (i: number) => void;
  outIdx: number;
  output: string;
  colors: Colors;
}) {
  const option = useMemo(() => {
    const ok = runs.rows.filter((r) => r.ok);
    if (ok.length === 0 || runs.inputNames.length === 0) return null;
    const point = (r: RunRow) => [r.inputs[inputIdx], r.outputs[outIdx], r.run, r.case];
    const others = ok.filter((r) => !r.isBase).map(point);
    const base = ok.filter((r) => r.isBase).map(point);
    const xs = ok.map((r) => r.inputs[inputIdx]);
    const ys = ok.map((r) => r.outputs[outIdx]);
    return {
      ...baseOption(c),
      grid: { left: 60, right: 20, top: 30, bottom: 44 },
      legend: { top: 0, textStyle: { color: c.text } },
      tooltip: {
        ...(baseOption(c).tooltip as object),
        trigger: "item",
        formatter: (p: { value: (number | string)[] }) =>
          `${p.value[2]} (${p.value[3]})<br/>${runs.inputNames[inputIdx]}: ${fmtNum(p.value[0] as number)}<br/>${output}: ${fmtNum(p.value[1] as number)}`,
      },
      xAxis: valueAxis(c, runs.inputNames[inputIdx], { ...paddedRange(xs), nameGap: 30 }),
      yAxis: valueAxis(c, output, { ...paddedRange(ys), nameGap: 48 }),
      series: [
        {
          type: "scatter",
          name: mode === "lhs" ? "Samples" : "Runs",
          symbolSize: 8,
          itemStyle: { color: c.accent, opacity: 0.8 },
          data: others,
        },
        {
          type: "scatter",
          name: "Base",
          symbol: "diamond",
          symbolSize: 14,
          itemStyle: { color: c.high, borderColor: c.text, borderWidth: 1 },
          data: base,
          z: 3,
        },
      ],
    };
  }, [runs, mode, inputIdx, outIdx, output, c]);

  return (
    <ChartCard title="Input against output">
      <div className="uncertainty-chart-controls">
        <label>
          Input
          <select className="field-select" value={inputIdx} onChange={(e) => onInput(parseInt(e.target.value, 10))}>
            {runs.inputNames.map((n, i) => (
              <option key={n} value={i}>
                {n}
              </option>
            ))}
          </select>
        </label>
      </div>
      {option ? <Chart option={option} height={280} /> : <p className="hint">No finished runs.</p>}
    </ChartCard>
  );
}

/** Numeric columns of a CSV table, to right-align them. */
function numericColumns(header: string[], rows: string[][]): boolean[] {
  return header.map((_, j) => rows.some((r) => r[j] !== "" && Number.isFinite(Number(r[j]))));
}

function fmtCell(cell: string): string {
  const v = Number(cell);
  if (cell === "" || !Number.isFinite(v)) return cell;
  return fmtNum(v);
}

export function ResultTable({ table }: { table: { header: string[]; rows: string[][] } }) {
  const numeric = numericColumns(table.header, table.rows);
  return (
    <table className="uncertainty-table uncertainty-results">
      <thead>
        <tr>
          {table.header.map((h, j) => (
            <th key={h} className={numeric[j] ? "num" : ""}>
              {h}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {table.rows.map((r, i) => (
          <tr key={i}>
            {r.map((c, j) => (
              <td key={j} className={numeric[j] ? "num" : ""}>
                {numeric[j] ? fmtCell(c) : c}
              </td>
            ))}
          </tr>
        ))}
      </tbody>
    </table>
  );
}

type SortKey = { col: number; desc: boolean };

/** Every run: inputs and the outputs that are used, sortable by any column; failed runs flagged. */
function RunTable({ runs, live }: { runs: UncertaintyRuns; live: number[] }) {
  const [sort, setSort] = useState<SortKey>({ col: 0, desc: false });
  const nIn = runs.inputNames.length;
  const header = ["Run", "Case", "Status", ...runs.inputNames, ...live.map((k) => runs.outputNames[k])];
  const cell = (r: RunRow, col: number): string | number | null => {
    if (col === 0) return r.run;
    if (col === 1) return r.case;
    if (col === 2) return r.ok ? "ok" : "failed";
    if (col < 3 + nIn) return r.inputs[col - 3];
    return r.ok ? r.outputs[live[col - 3 - nIn]] : null;
  };
  const rows = [...runs.rows].sort((a, b) => {
    const x = cell(a, sort.col);
    const y = cell(b, sort.col);
    // Failed runs have no outputs; keep them last whichever way the column sorts.
    if (x === null || y === null) return x === y ? 0 : x === null ? 1 : -1;
    const d = typeof x === "number" && typeof y === "number" ? x - y : String(x).localeCompare(String(y));
    return sort.desc ? -d : d;
  });
  const hidden = runs.outputNames.length - live.length;
  return (
    <details className="uncertainty-details" open>
      <summary>
        Runs ({runs.rows.length}
        {runs.rows.some((r) => !r.ok) ? `, ${runs.rows.filter((r) => !r.ok).length} failed` : ""})
      </summary>
      <p className="hint">
        Click a column to sort. {hidden > 0 && `${hidden} outputs that are zero in every run are hidden.`}
      </p>
      <div className="uncertainty-runs-wrap">
        <table className="uncertainty-table uncertainty-results uncertainty-runs">
          <thead>
            <tr>
              {header.map((h, j) => (
                <th
                  key={h}
                  className={`${j >= 3 ? "num " : ""}sortable${j === 3 ? " col-group-start" : ""}${j === 3 + nIn ? " col-group-start" : ""}`}
                  onClick={() => setSort((s) => ({ col: j, desc: s.col === j ? !s.desc : false }))}
                  title="Sort by this column"
                >
                  {h}
                  {sort.col === j && <span className="sort-mark">{sort.desc ? " ▼" : " ▲"}</span>}
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((r) => (
              <tr key={r.run} className={!r.ok ? "run-failed" : r.isBase ? "run-base" : ""}>
                {header.map((_, j) => {
                  const v = cell(r, j);
                  const cls = `${j >= 3 ? "num" : ""}${j === 3 || j === 3 + nIn ? " col-group-start" : ""}`;
                  if (j === 2 && !r.ok)
                    return (
                      <td key={j} className="run-status-failed" title={r.status}>
                        ⚠ failed
                      </td>
                    );
                  return (
                    <td key={j} className={cls}>
                      {typeof v === "number" ? fmtNum(v) : (v ?? "")}
                    </td>
                  );
                })}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </details>
  );
}
