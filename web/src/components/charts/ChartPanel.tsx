import { Card } from "@bixlab/mtone";
import { useCallback, useId, useLayoutEffect, useRef, useState } from "react";
import type uPlot from "uplot";
import { UPlotBridge, type ChartHandle } from "./UPlotBridge";
import { chartColors, formatChartTime, formatChartValue } from "./chartDisplay";
import "./chart-panel.css";

type Props = {
  title: string;
  labels: [string, string, string?];
  unit: string;
  theme: "light" | "dark";
  syncKey: string;
  data: uPlot.AlignedData;
  context?: string;
  height?: number;
  timeMode?: "latest" | "range";
  onZoomRange?: (startMs: number, endMs: number) => void;
  formatValue?: (value: number | null | undefined, unit: string) => string;
  seriesStyles?: readonly { dash?: number[] }[];
  emptyLabel?: string;
  waitingLabel?: string;
  waitForTrend?: boolean;
};

export function ChartPanel({
  title, labels, unit, theme, syncKey, data, context, height = 180, timeMode = "latest", onZoomRange,
  formatValue = formatChartValue, seriesStyles,
  emptyLabel = "暂无样本", waitingLabel = "等待更多采样", waitForTrend = timeMode !== "range",
}: Props) {
  const heading = useId();
  const ref = useRef<ChartHandle>(null);
  const [cursorTime, setCursorTime] = useState<number | null>(null);
  const requiredPoints = waitForTrend ? 2 : 1;
  let count = 0;
  for (let i = 0; i < data[0].length && count < requiredPoints; i++) {
    if (labels.some((_, j) => Number.isFinite(data[j + 1]?.[i]))) count++;
  }
  const showChart = count >= requiredPoints;
  const onCursorReadout = useCallback((ts: number | null) => setCursorTime(ts), []);

  useLayoutEffect(() => {
    if (showChart) ref.current?.setData(data);
    else setCursorTime(null);
  }, [data, showChart]);

  const cursorIndex = showChart && cursorTime !== null ? data[0].indexOf(cursorTime) : -1;
  const index = cursorIndex >= 0 ? cursorIndex : data[0].length - 1;
  const time = data[0][index];

  return (
    <Card className="chart-panel">
      <section aria-labelledby={heading}>
        <div className="chart-panel-header">
          <h3 id={heading} className="section-title">{title}</h3>
          {context && <span className="chart-panel-context muted">{context}</span>}
        </div>
        {showChart ? (
          <UPlotBridge
            ref={ref}
            title=""
            labels={labels}
            unit={unit}
            height={height}
            themeKey={theme}
            syncKey={syncKey}
            initialData={data}
            onCursorReadout={onCursorReadout}
            onZoomRange={onZoomRange}
            seriesStyles={seriesStyles}
          />
        ) : (
          <div className="chart-panel-empty muted" style={{ minHeight: height }}>
            {count > 0 ? waitingLabel : emptyLabel}
          </div>
        )}
        <div className="chart-panel-readout tabular">
          <span className="muted chart-panel-time">
            {cursorIndex >= 0 ? "游标" : timeMode === "range" ? "末次" : "最新"}{" "}
            {time === undefined ? "—" : formatChartTime(time)}
          </span>
          <dl className="chart-panel-series">
            {labels.map((label, i) => label && (
              <div key={label}>
                <dt>
                  <span className="chart-panel-swatch" style={{ color: chartColors[i] }}
                    data-dashed={Boolean(seriesStyles?.[i]?.dash?.length)} aria-hidden="true" />
                  {label}
                </dt>
                <dd>{formatValue(data[i + 1]?.[index], unit)}</dd>
              </div>
            ))}
          </dl>
        </div>
      </section>
    </Card>
  );
}
