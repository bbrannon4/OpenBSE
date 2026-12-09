import { useMemo, useRef, useState, useEffect } from "react";
import ReactEChartsCore from "echarts-for-react/lib/core";
import * as echarts from "echarts/core";
import { LineChart } from "echarts/charts";
import {
  GridComponent,
  TooltipComponent,
  LegendComponent,
  DataZoomComponent,
  ToolboxComponent,
  GraphicComponent,
} from "echarts/components";
import { CanvasRenderer } from "echarts/renderers";
import type { ParsedCsv, AggregationMode } from "../lib/csv";
import { aggregateData } from "../lib/csv";
import { convertValue, getDisplayUnit, type UnitSystem } from "../lib/units";
import { useChartTheme, seriesPalette, withAlpha } from "../lib/chart-theme";

echarts.use([
  LineChart,
  GridComponent,
  TooltipComponent,
  LegendComponent,
  DataZoomComponent,
  ToolboxComponent,
  GraphicComponent,
  CanvasRenderer,
]);

interface TimeSeriesChartProps {
  parsed: ParsedCsv;
  selectedVarIndices: Set<number>;
  aggregation: AggregationMode;
  unitSystem?: UnitSystem;
}

export function TimeSeriesChart({
  parsed,
  selectedVarIndices,
  aggregation,
  unitSystem = "SI",
}: TimeSeriesChartProps) {
  const chartRef = useRef<ReactEChartsCore>(null);
  const theme = useChartTheme();
  const indices = useMemo(
    () => Array.from(selectedVarIndices),
    [selectedVarIndices]
  );

  // Track whether selected variables changed (needs full replace) vs just unit/agg change (merge ok)
  const prevIndicesRef = useRef<string>("");
  const indicesKey = indices.join(",");
  const [needsFullReplace, setNeedsFullReplace] = useState(true);
  useEffect(() => {
    if (prevIndicesRef.current !== indicesKey) {
      setNeedsFullReplace(true);
      prevIndicesRef.current = indicesKey;
    } else {
      setNeedsFullReplace(false);
    }
  }, [indicesKey, unitSystem, aggregation]);

  const { labels, series } = useMemo(
    () => aggregateData(parsed, indices, aggregation),
    [parsed, indices, aggregation]
  );

  const option = useMemo(() => {
    const t = theme;
    const seriesColors = seriesPalette(t);
    if (indices.length === 0) {
      return {
        graphic: {
          type: "text",
          left: "center",
          top: "center",
          style: {
            text: "Select variables from the left panel to chart",
            fill: t.muted,
            fontSize: 14,
          },
        },
      };
    }

    // Group selected variables by display unit for multi Y-axis
    const unitMap = new Map<string, number[]>();
    for (const idx of indices) {
      const v = parsed.variables[idx];
      const siUnit = v.unit === "-" ? "" : v.unit;
      const displayUnit = siUnit ? getDisplayUnit(siUnit, unitSystem) : "";
      const arr = unitMap.get(displayUnit) ?? [];
      arr.push(idx);
      unitMap.set(displayUnit, arr);
    }

    const unitList = Array.from(unitMap.keys());
    // Limit to 3 Y-axes max for readability
    const maxAxes = Math.min(unitList.length, 3);

    const yAxis = unitList.slice(0, maxAxes).map((unit, i) => ({
      type: "value" as const,
      name: unit || "Value",
      position: i === 0 ? ("left" as const) : ("right" as const),
      offset: i > 1 ? (i - 1) * 60 : 0,
      axisLabel: {
        color: t.secondary,
        fontSize: 10,
      },
      axisLine: {
        show: true,
        lineStyle: { color: t.border },
      },
      splitLine: {
        lineStyle: { color: t.border, type: "dashed" as const },
      },
      nameTextStyle: {
        color: t.secondary,
        fontSize: 11,
      },
    }));

    // Map unit -> axis index (overflow goes to last axis)
    const unitToAxis = new Map<string, number>();
    for (let i = 0; i < unitList.length; i++) {
      unitToAxis.set(unitList[i], Math.min(i, maxAxes - 1));
    }

    let colorIdx = 0;
    const seriesConfig = indices.map((varIdx) => {
      const v = parsed.variables[varIdx];
      const siUnit = v.unit === "-" ? "" : v.unit;
      const displayUnit = siUnit ? getDisplayUnit(siUnit, unitSystem) : "";
      const axisIdx = unitToAxis.get(displayUnit) ?? 0;
      const rawData = series.get(varIdx) ?? [];
      // Convert data if IP
      const data = unitSystem === "IP" && siUnit
        ? rawData.map((val) => convertValue(val, siUnit, unitSystem))
        : rawData;
      const color = seriesColors[colorIdx % seriesColors.length];
      colorIdx++;

      return {
        name: v.raw,
        type: "line" as const,
        yAxisIndex: axisIdx,
        data,
        showSymbol: false,
        lineStyle: { width: 1.5, color },
        itemStyle: { color },
        sampling: "lttb" as const,
        large: true,
        largeThreshold: 5000,
      };
    });

    return {
      backgroundColor: "transparent",
      animation: false,
      tooltip: {
        trigger: "axis" as const,
        backgroundColor: t.panel,
        borderColor: t.border,
        textStyle: { color: t.text, fontSize: 11 },
        axisPointer: { type: "cross" as const },
        confine: true,
        valueFormatter: (value: unknown) => {
          if (typeof value !== "number" || !isFinite(value)) return String(value);
          const abs = Math.abs(value);
          if (abs === 0) return "0";
          if (abs >= 1e6) return value.toExponential(2);
          if (abs >= 100) return value.toLocaleString(undefined, { maximumFractionDigits: 1 });
          if (abs >= 1) return value.toLocaleString(undefined, { maximumFractionDigits: 2 });
          if (abs >= 0.01) return value.toLocaleString(undefined, { maximumFractionDigits: 3 });
          return value.toExponential(2);
        },
      },
      legend: {
        show: indices.length <= 10,
        type: "scroll" as const,
        bottom: 40,
        textStyle: { color: t.secondary, fontSize: 10 },
        pageTextStyle: { color: t.secondary },
        pageIconColor: t.accent,
        pageIconInactiveColor: t.muted,
        formatter: (name: string) => {
          // Shorten legend: show "Component:var" truncated
          return name.length > 40 ? name.slice(0, 37) + "..." : name;
        },
      },
      grid: {
        left: 60,
        right: maxAxes > 1 ? 60 + (maxAxes - 1) * 60 : 60,
        top: 20,
        bottom: indices.length <= 10 ? 100 : 60,
        containLabel: false,
      },
      xAxis: {
        type: "category" as const,
        data: labels,
        axisLabel: {
          color: t.secondary,
          fontSize: 10,
          rotate: 0,
          interval: "auto" as const,
        },
        axisLine: { lineStyle: { color: t.border } },
      },
      yAxis,
      series: seriesConfig,
      dataZoom: [
        {
          type: "inside" as const,
          xAxisIndex: 0,
          filterMode: "none" as const,
        },
        {
          type: "slider" as const,
          xAxisIndex: 0,
          bottom: 5,
          height: 20,
          borderColor: t.border,
          backgroundColor: t.background,
          fillerColor: withAlpha(t.accent, 0.15),
          handleStyle: { color: t.accent },
          textStyle: { color: t.secondary, fontSize: 10 },
          dataBackground: {
            lineStyle: { color: t.accentDim },
            areaStyle: { color: withAlpha(t.accent, 0.1) },
          },
        },
      ],
      toolbox: {
        right: 10,
        top: 0,
        feature: {
          dataZoom: {
            yAxisIndex: "none" as const,
            iconStyle: { borderColor: t.secondary },
          },
          restore: { iconStyle: { borderColor: t.secondary } },
        },
        iconStyle: { borderColor: t.muted },
        emphasis: { iconStyle: { borderColor: t.accent } },
      },
    };
  }, [parsed, indices, labels, series, unitSystem, theme]);

  return (
    <div className="chart-container">
      <ReactEChartsCore
        ref={chartRef}
        echarts={echarts}
        option={option}
        style={{ height: "100%", width: "100%" }}
        notMerge={needsFullReplace}
        lazyUpdate={true}
      />
    </div>
  );
}
