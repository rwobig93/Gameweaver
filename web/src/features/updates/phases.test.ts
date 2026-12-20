import { outcomeText, phaseSteps } from "./phases";

const states = (steps: ReturnType<typeof phaseSteps>) => steps.map((step) => `${step.key}:${step.state}`);

describe("phaseSteps", () => {
	it("marks the steps before the current phase done", () => {
		expect(states(phaseSteps("apply", "snapshot", true))).toEqual([
			"precheck:done",
			"download:done",
			"maintenance:done",
			"snapshot:current",
			"handover:pending",
			"staged:pending",
			"applied:pending",
			"restoring:pending",
			"confirmed:pending",
		]);
	});

	it("leaves out the restore step when nothing is restored", () => {
		expect(phaseSteps("apply", "applied", false).map((step) => step.key)).not.toContain("restoring");
		expect(phaseSteps("apply", "restoring", false).map((step) => step.key)).toContain("restoring");
	});

	it("completes every step once confirmed", () => {
		expect(phaseSteps("apply", "confirmed", false).every((step) => step.state === "done")).toBe(true);
	});

	it("fails the last step of an attempt that rolled back", () => {
		const steps = phaseSteps("apply", "rolled_back", true);
		expect(steps.at(-1)).toMatchObject({ key: "confirmed", state: "failed" });
		expect(steps.find((step) => step.key === "restoring")?.state).toBe("done");
	});

	it("uses the rollback steps for a rollback", () => {
		expect(phaseSteps("rollback", "staged", false).map((step) => step.key)).toEqual([
			"precheck",
			"maintenance",
			"handover",
			"staged",
			"applied",
			"confirmed",
		]);
	});

	it("shows nothing as current for an unknown phase", () => {
		expect(phaseSteps("apply", "idle", false).every((step) => step.state === "pending")).toBe(true);
	});
});

describe("outcomeText", () => {
	it("names the running version", () => {
		expect(outcomeText("succeeded", "1.3.0", "1.2.0")).toBe("Gameweaver 1.3.0 is running");
		expect(outcomeText("rolled_back", "1.3.0", "1.2.0")).toContain("1.2.0 is running again");
		expect(outcomeText(null, "1.3.0", "1.2.0")).toBe("");
	});
});
