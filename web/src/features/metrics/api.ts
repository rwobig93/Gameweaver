import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type MetricsRange = "5m" | "1h" | "24h" | "7d";

export const RANGES: ReadonlyArray<{ value: MetricsRange; label: string; ms: number }> = [
	{ value: "5m", label: "5 minutes", ms: 5 * 60_000 },
	{ value: "1h", label: "1 hour", ms: 60 * 60_000 },
	{ value: "24h", label: "24 hours", ms: 24 * 60 * 60_000 },
	{ value: "7d", label: "7 days", ms: 7 * 24 * 60 * 60_000 },
];

export type MetricPoint = components["schemas"]["ServerMetricPoint"];
export type MetricsHistory = components["schemas"]["ServerMetricsHistory"];

/** Calls behind the metrics charts. */
export class MetricsApi {
	public async history(id: string, range: MetricsRange): Promise<MetricsHistory> {
		return unwrap(await api.GET("/api/v1/servers/{id}/metrics", { params: { path: { id }, query: { range } } }));
	}
}

export const metricsApi = new MetricsApi();
