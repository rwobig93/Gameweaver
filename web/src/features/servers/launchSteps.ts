import type { ConsoleStep } from "@/features/console";
import type { Resolved } from "@/features/profiles/definition";

interface StepInfo {
	key: string;
	os?: string | null;
	priority?: number;
	primary?: boolean;
}

/**
 * Console outputs of the launch steps that apply to the host's OS. The primary step is the one marked primary, else the
 * last in start order (ascending priority, ties in declaration order).
 */
export function consoleSteps(resolved: Resolved | undefined, hostOs: string | undefined): ConsoleStep[] {
	const all = (resolved?.launch ?? []).map((entry) => entry.step as StepInfo);
	const applicable = all
		.map((step, index) => ({ step, index }))
		.filter(({ step }) => !step.os || !hostOs || step.os === hostOs)
		.sort((a, b) => (a.step.priority ?? 0) - (b.step.priority ?? 0) || a.index - b.index)
		.map(({ step }) => step);
	if (applicable.length < 2) {
		return [];
	}
	const primary = applicable.find((step) => step.primary) ?? applicable[applicable.length - 1];
	return applicable.map((step) => ({ key: step.key, label: step === primary ? `${step.key} (main)` : step.key, primary: step === primary }));
}
