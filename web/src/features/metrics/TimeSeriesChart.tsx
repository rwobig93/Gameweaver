import { useId, useState } from "react";
import { cx } from "@/components/ui/cx";
import { niceMax } from "./format";
import classes from "./Metrics.module.css";

export interface ChartSeries {
	name: string;
	/** One value per time; null breaks the line. */
	values: ReadonlyArray<number | null>;
}

export interface TimeSeriesChartProps {
	/** Accessible name of the chart. */
	label: string;
	times: readonly number[];
	series: readonly ChartSeries[];
	formatValue: (value: number) => string;
	formatTime: (ms: number) => string;
	/** Id of the element holding the text summary. */
	describedBy?: string;
}

/** Drawing width until the element is measured. */
const DEFAULT_WIDTH = 640;
const HEIGHT = 180;
const PAD = { left: 72, right: 12, top: 10, bottom: 24 };

/** The rendered width of an element, so one drawing unit is one CSS pixel and axis text keeps its size. */
function useWidth(): [(element: SVGSVGElement | null) => (() => void) | undefined, number] {
	const [width, setWidth] = useState(DEFAULT_WIDTH);
	const ref = (element: SVGSVGElement | null): (() => void) | undefined => {
		if (!element || typeof ResizeObserver === "undefined") {
			return undefined;
		}
		const observer = new ResizeObserver(([entry]) => {
			const next = Math.round(entry?.contentRect.width ?? 0);
			if (next > 0) {
				setWidth(next);
			}
		});
		observer.observe(element);
		return () => observer.disconnect();
	};
	return [ref, width];
}

/** Dependency-free SVG line chart themed by CSS tokens; it never animates. */
export function TimeSeriesChart({ label, times, series, formatValue, formatTime, describedBy }: TimeSeriesChartProps) {
	const titleId = useId();
	const [ref, width] = useWidth();
	const first = times[0];
	const last = times[times.length - 1];
	const peak = Math.max(0, ...series.flatMap((item) => item.values.filter((value): value is number => value !== null)));
	const top = niceMax(peak);
	const innerWidth = width - PAD.left - PAD.right;
	const innerHeight = HEIGHT - PAD.top - PAD.bottom;
	const span = first !== undefined && last !== undefined && last > first ? last - first : 1;
	const x = (at: number): number => PAD.left + (innerWidth * (at - (first ?? 0))) / span;
	const y = (value: number): number => PAD.top + innerHeight - (innerHeight * value) / top;

	const path = (values: ReadonlyArray<number | null>): string => {
		let d = "";
		let pen = false;
		values.forEach((value, index) => {
			const at = times[index];
			if (value === null || at === undefined) {
				pen = false;
				return;
			}
			d += `${pen ? "L" : "M"}${x(at).toFixed(1)} ${y(value).toFixed(1)}`;
			pen = true;
		});
		return d;
	};

	return (
		<svg ref={ref} className={classes.chart} viewBox={`0 0 ${width} ${HEIGHT}`} role="img" aria-labelledby={titleId} aria-describedby={describedBy}>
			<title id={titleId}>{label}</title>
			{[0, 0.5, 1].map((fraction) => (
				<g key={fraction}>
					<line className={classes.grid} x1={PAD.left} x2={width - PAD.right} y1={y(top * fraction)} y2={y(top * fraction)} />
					<text className={classes.axis} x={PAD.left - 6} y={y(top * fraction) + 4} textAnchor="end">
						{formatValue(top * fraction)}
					</text>
				</g>
			))}
			{first !== undefined && last !== undefined ? (
				<>
					<text className={classes.axis} x={PAD.left} y={HEIGHT - 6} textAnchor="start">
						{formatTime(first)}
					</text>
					<text className={classes.axis} x={width - PAD.right} y={HEIGHT - 6} textAnchor="end">
						{formatTime(last)}
					</text>
				</>
			) : null}
			{series.map((item, index) => (
				<path key={item.name} className={cx(classes.line, classes[`tone${index % 3}`])} d={path(item.values)} fill="none" />
			))}
		</svg>
	);
}
