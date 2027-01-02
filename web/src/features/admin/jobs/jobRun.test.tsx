import { act, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ApiError } from "@/lib/api/errors";
import type { EventPayload } from "@/lib/protocol/gen/browser/EventPayload";
import type { JobLogLine } from "@/lib/protocol/gen/browser/JobLogLine";
import { type TopicListener, wsManager } from "@/lib/ws/manager";
import { axeViolations } from "@/test/axe";
import { renderWithApp } from "@/test/renderApp";
import { fakeSession } from "@/test/session";
import { jobsApi, type RunView } from "./api";
import { announcement, startedBy } from "./format";
import { JobPage } from "./JobPage";
import { JobRunPage } from "./JobRunPage";
import { JobLog } from "./jobLog";
import { newestRun } from "./runState";
import { REFRESH_THROTTLE_MS } from "./useJobList";
import { OFFLINE_POLL_MS } from "./useJobRun";

const ADMIN = fakeSession({ admin: true });
const GAMES = fakeSession({ verbs: ["game.manage"] });

function run(overrides: Partial<RunView> = {}): RunView {
	return {
		id: "r1",
		job: "steam.sync",
		started_at: "2026-12-20T10:00:00.000Z",
		finished_at: null,
		outcome: "running",
		message: "",
		trigger: "manual",
		started_by: { id: "u1", name: "ada" },
		stage: "Reading servers",
		done: 1,
		total: 4,
		counters: { added: 2 },
		log_lines: 1,
		log_dropped: 0,
		progress_at: "2026-12-20T10:00:01.000Z",
		...overrides,
	};
}

function line(seq: number, overrides: Partial<JobLogLine> = {}): JobLogLine {
	return { seq, at: "2026-12-20T10:00:01.000Z", level: "info", text: `line ${seq}`, ...overrides };
}

/** Takes the place of the socket: the test delivers what the server would. */
function fakeTopics() {
	const listeners = new Map<string, TopicListener>();
	vi.spyOn(wsManager, "subscribe").mockImplementation((topic, listener) => {
		listeners.set(topic, listener);
		return () => listeners.delete(topic);
	});
	return {
		listeners,
		async emit(topic: string, payload: EventPayload): Promise<void> {
			await act(async () => {
				listeners.get(topic)?.onEvent(payload, 1);
				await new Promise((resolve) => requestAnimationFrame(resolve));
			});
		},
	};
}

afterEach(() => vi.restoreAllMocks());

describe("JobLog", () => {
	const texts = (log: JobLog) => JobLog.items(log.state.value, ["info", "warning", "error"]).map((item) => (item.kind === "line" ? item.text : item.kind));

	it("reads a gap again and marks the numbers the server left out", async () => {
		const read = vi.fn(async (after: number) => ({ lines: [line(1), line(2), line(6), line(7)].filter((entry) => entry.seq > after), more: false }));
		const log = new JobLog(read);
		log.add([line(1), line(7)]);
		await log.sync();
		expect(read).toHaveBeenCalledWith(1);
		expect(texts(log)).toEqual(["line 1", "line 2", "gap", "line 6", "line 7"]);
	});

	it("reads on while the server has more and stops when nothing new comes", async () => {
		const read = vi.fn(async (after: number) => ({ lines: after < 2 ? [line(after + 1)] : [], more: after < 1 }));
		const log = new JobLog(read);
		log.expect(5);
		await log.sync();
		expect(read.mock.calls.map(([after]) => after)).toEqual([0, 1, 2]);
		expect(texts(log)).toEqual(["line 1", "line 2"]);
	});

	it("filters by level and names it, keeping markup as text", () => {
		const log = new JobLog(async () => ({ lines: [], more: false }));
		log.add([line(1), line(2, { level: "error", text: "<b>boom</b>" })]);
		expect(JobLog.items(log.state.value, ["error"])).toMatchObject([{ kind: "line", stream: "stderr", text: "Error: <b>boom</b>" }]);
	});
});

describe("run state", () => {
	it("never takes back an end or newer progress", () => {
		const ended = run({ outcome: "success" });
		expect(newestRun(ended, run())).toBe(ended);
		const newer = run({ done: 3, progress_at: "2026-12-20T10:00:05.000Z" });
		expect(newestRun(newer, run())).toBe(newer);
		expect(newestRun(newer, ended)).toBe(ended);
	});

	it("announces stages and quarters, and says who started a run", () => {
		expect(announcement(run({ done: 7, total: 10 }))).toBe("Reading servers, 50 percent");
		expect(announcement(run({ total: null }))).toBe("Reading servers");
		expect(announcement(run({ outcome: "failed" }))).toBe("Run ended: failed");
		expect(startedBy(run())).toBe("ada");
		expect(startedBy(run({ started_by: null }))).toBe("The server");
		expect(startedBy(run({ trigger: "schedule" }))).toBe("Schedule");
	});
});

describe("JobRunPage", () => {
	it("follows a run from running to its end", async () => {
		const topics = fakeTopics();
		const get = vi.spyOn(jobsApi, "getRun").mockResolvedValue(run());
		vi.spyOn(jobsApi, "log").mockResolvedValue({ lines: [line(1)], more: false });
		await renderWithApp(<JobRunPage runId="r1" />, "/", ADMIN);
		expect(await screen.findByRole("progressbar", { name: "Progress of Steam sync" })).toHaveAttribute("value", "1");
		expect(await screen.findByText("line 1")).toBeInTheDocument();

		await topics.emit("job:r1", { type: "job_log", lines: [line(2, { level: "warning" })] });
		expect(await screen.findByText("Warning: line 2")).toBeInTheDocument();

		get.mockResolvedValue(run({ outcome: "success", finished_at: "2026-12-20T10:01:00.000Z", message: "added 2 games" }));
		await topics.emit("job:r1", {
			type: "job_run",
			run: {
				run_id: "r1",
				job: "steam.sync",
				outcome: "success",
				stage: "Reading servers",
				done: 4,
				total: 4,
				message: "added 2 games",
				counters: { added: 2 },
				log_lines: 2,
				log_dropped: 0,
				at: "2026-12-20T10:01:00.000Z",
			},
		});
		expect(await screen.findByText("Finished")).toBeInTheDocument();
		expect(screen.queryByRole("progressbar")).not.toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Cancel run" })).not.toBeInTheDocument();
		await waitFor(() => expect(screen.getByText("60 s")).toBeInTheDocument());
		expect(await axeViolations()).toEqual([]);
	});

	it("cancels after a confirmation", async () => {
		fakeTopics();
		vi.spyOn(jobsApi, "getRun").mockResolvedValue(run({ total: null }));
		vi.spyOn(jobsApi, "log").mockResolvedValue({ lines: [], more: false });
		const cancel = vi.spyOn(jobsApi, "cancel").mockResolvedValue(run());
		await renderWithApp(<JobRunPage runId="r1" />, "/", ADMIN);
		expect(await screen.findByRole("progressbar")).not.toHaveAttribute("value");
		await userEvent.click(screen.getByRole("button", { name: "Cancel run" }));
		expect(cancel).not.toHaveBeenCalled();
		await userEvent.click(within(screen.getByRole("alertdialog")).getByRole("button", { name: "Cancel run" }));
		await waitFor(() => expect(cancel).toHaveBeenCalledWith("r1"));
	});

	it("offers someone who only manages games neither Cancel nor the job pages", async () => {
		fakeTopics();
		vi.spyOn(jobsApi, "getRun").mockResolvedValue(run({ log_dropped: 5 }));
		vi.spyOn(jobsApi, "log").mockResolvedValue({ lines: [line(1)], more: false });
		await renderWithApp(<JobRunPage runId="r1" />, "/", GAMES);
		expect(await screen.findByText(/This log was shortened: 5 lines/)).toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Cancel run" })).not.toBeInTheDocument();
		expect(screen.queryByRole("link", { name: "All runs" })).not.toBeInTheDocument();
	});

	it("keeps what it showed when the run is removed", async () => {
		const topics = fakeTopics();
		const get = vi.spyOn(jobsApi, "getRun").mockResolvedValue(run());
		vi.spyOn(jobsApi, "log").mockResolvedValue({ lines: [], more: false });
		await renderWithApp(<JobRunPage runId="r1" />, "/", ADMIN);
		await screen.findByRole("progressbar");
		get.mockRejectedValue(new ApiError(404, "not_found", "no such run", "req-1"));
		act(() => topics.listeners.get("job:r1")?.onSubscribed?.());
		expect(await screen.findByText(/This run was removed/)).toBeInTheDocument();
		expect(screen.getByText("ada")).toBeInTheDocument();
	});

	it("says so when there is no such run", async () => {
		fakeTopics();
		vi.spyOn(jobsApi, "getRun").mockRejectedValue(new ApiError(404, "not_found", "no such run", "req-1"));
		vi.spyOn(jobsApi, "log").mockRejectedValue(new ApiError(404, "not_found", "no such run", "req-1"));
		await renderWithApp(<JobRunPage runId="r0" />, "/", ADMIN);
		expect(await screen.findByText("Run not found")).toBeInTheDocument();
	});
});

describe("JobPage", () => {
	it("shows the schedule and the run history", async () => {
		fakeTopics();
		vi.spyOn(jobsApi, "list").mockResolvedValue([
			{
				name: "steam.sync",
				description: "Reads the server list",
				enabled: true,
				schedule: "daily 04:00",
				default_schedule: "daily 04:00",
				overridden: false,
				next_run: "2026-12-21T04:00:00Z",
				running: false,
				last_run: null,
			},
		]);
		vi.spyOn(jobsApi, "runs").mockResolvedValue({
			items: [run({ outcome: "failed", finished_at: "2026-12-20T10:00:05.000Z", message: "Steam did not answer" })],
			page: 1,
			per_page: 20,
			total: 1,
		});
		await renderWithApp(<JobPage name="steam.sync" />, "/", ADMIN);
		const row = await screen.findByRole("row", { name: /Steam did not answer/ });
		expect(row).toHaveTextContent("failed");
		expect(row).toHaveTextContent("5 s");
		expect(row).toHaveTextContent("ada");
		expect(within(row).getByRole("link")).toHaveAttribute("href", "/admin/jobs/runs/r1");
		expect(screen.getByText("Reads the server list")).toBeInTheDocument();
	});
});

describe("job list and history", () => {
	const job = {
		name: "steam.sync",
		description: "Reads the server list",
		enabled: true,
		schedule: "daily 04:00",
		default_schedule: "daily 04:00",
		overridden: false,
		next_run: null,
		running: false,
		last_run: null,
	};
	const event = { run_id: "r1", job: "steam.sync", outcome: "running", stage: "Reading", done: 1, total: 4, message: "" };
	const jobRunEvent = { type: "job_run", run: { ...event, counters: {}, log_lines: 0, log_dropped: 0, at: "2026-12-20T10:00:00.000Z" } } as const;
	const page = (items: RunView[]) => ({ items, page: 1, per_page: 20, total: items.length });

	afterEach(() => vi.useRealTimers());

	it("reads the list again for run events only, and not for each of them", async () => {
		vi.useFakeTimers({ shouldAdvanceTime: true });
		const topics = fakeTopics();
		const list = vi.spyOn(jobsApi, "list").mockResolvedValue([job]);
		vi.spyOn(jobsApi, "runs").mockResolvedValue(page([]));
		await renderWithApp(<JobPage name="steam.sync" />, "/", ADMIN);
		await screen.findByText("Reads the server list");
		list.mockClear();

		await topics.emit("jobs", { type: "activity", activity: { id: "a", kind: "server_start", state: "running" } as never });
		await act(() => vi.advanceTimersByTimeAsync(REFRESH_THROTTLE_MS * 2));
		expect(list).not.toHaveBeenCalled();

		for (let index = 0; index < 5; index += 1) {
			await topics.emit("jobs", jobRunEvent);
		}
		expect(list).toHaveBeenCalledTimes(1);
		await act(() => vi.advanceTimersByTimeAsync(REFRESH_THROTTLE_MS * 3));
		expect(list).toHaveBeenCalledTimes(2);
	});

	it("polls the history of an active run without a live connection", async () => {
		vi.useFakeTimers({ shouldAdvanceTime: true });
		fakeTopics();
		vi.spyOn(jobsApi, "list").mockResolvedValue([job]);
		const runs = vi.spyOn(jobsApi, "runs").mockResolvedValue(page([run()]));
		await renderWithApp(<JobPage name="steam.sync" />, "/", ADMIN);
		await screen.findByRole("row", { name: /running/ });
		runs.mockResolvedValue(page([run({ outcome: "success", finished_at: "2026-12-20T10:01:00.000Z" })]));
		await act(() => vi.advanceTimersByTimeAsync(OFFLINE_POLL_MS));
		expect(await screen.findByRole("row", { name: /success/ })).toBeInTheDocument();
		runs.mockClear();
		await act(() => vi.advanceTimersByTimeAsync(OFFLINE_POLL_MS * 2));
		expect(runs).not.toHaveBeenCalled();
	});
});
