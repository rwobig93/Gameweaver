import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { ApiError } from "@/lib/api/errors";
import { axeViolations } from "@/test/axe";
import { renderWithApp } from "@/test/renderApp";
import { type Schedule, type ScheduleList, schedulesApi } from "./api";
import { SchedulesPanel } from "./index";

function schedule(over: Partial<Schedule> = {}): Schedule {
	return {
		id: "sch1",
		server_id: "s1",
		name: "Nightly restart",
		kind: "daily_at",
		schedule: "04:00",
		tz: "UTC",
		action: "restart",
		params: {},
		warn_before_secs: 0,
		warn_command_template: "",
		warn_via: "console",
		missed_policy: "skip",
		enabled: true,
		disabled_reason: null,
		created_by: "u1",
		run_as: "u1",
		next_run_at: "2030-01-02T04:00:00Z",
		last_run_at: null,
		last_outcome: null,
		created_at: "2029-12-01T00:00:00Z",
		updated_at: "2029-12-01T00:00:00Z",
		...over,
	};
}

function list(items: Schedule[]): ScheduleList {
	return { items, limit: 20, default_tz: "UTC" };
}

afterEach(() => {
	vi.restoreAllMocks();
});

describe("SchedulesPanel", () => {
	it("lists the schedules with their cadence and actions", async () => {
		vi.spyOn(schedulesApi, "list").mockResolvedValue(
			list([schedule(), schedule({ id: "sch2", name: "Log cleanup", action: "cleanup", kind: "cron", schedule: "0 3 * * 1" })]),
		);
		const { container } = await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		expect(await screen.findByRole("rowheader", { name: /Nightly restart/ })).toBeInTheDocument();
		expect(screen.getByText("Every day at 04:00 (UTC)")).toBeInTheDocument();
		expect(screen.getByText("Cron 0 3 * * 1 (UTC)")).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Run now for Nightly restart" })).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Runs of Log cleanup" })).toBeInTheDocument();
		expect(await axeViolations(container)).toEqual([]);
	});

	it("shows the empty state", async () => {
		vi.spyOn(schedulesApi, "list").mockResolvedValue(list([]));
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		expect(await screen.findByText("No scheduled tasks")).toBeInTheDocument();
	});

	it("checks the form before it creates a schedule", async () => {
		// Pasted, and no pause between keys in this file: typed key by key this ran out of time on a busy runner
		const user = userEvent.setup({ delay: null });
		vi.spyOn(schedulesApi, "list").mockResolvedValue(list([]));
		vi.spyOn(schedulesApi, "preview").mockResolvedValue({ tz: "UTC", next_runs: [] });
		const create = vi.spyOn(schedulesApi, "create").mockResolvedValue(schedule());
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		await user.click(await screen.findByRole("button", { name: "New schedule" }));

		const save = await screen.findByRole("button", { name: "Save" });
		expect(save).toBeDisabled();
		expect(screen.getByText("Enter a name of up to 64 characters")).toBeInTheDocument();

		await user.type(screen.getByRole("textbox", { name: "Warn players (minutes ahead)" }), "{Backspace}99");
		expect(screen.getByText("Enter 0 to 60 minutes")).toBeInTheDocument();
		await user.clear(screen.getByRole("textbox", { name: "Warn players (minutes ahead)" }));
		await user.type(screen.getByRole("textbox", { name: "Warn players (minutes ahead)" }), "0");
		await user.click(screen.getByRole("textbox", { name: "Name" }));
		await user.paste("Nightly restart");
		expect(save).toBeEnabled();

		await user.click(save);
		await waitFor(() => expect(create).toHaveBeenCalledTimes(1));
		expect(create).toHaveBeenCalledWith(
			"s1",
			expect.objectContaining({ name: "Nightly restart", kind: "daily_at", schedule: "04:00", tz: "UTC", action: "restart", warn_before_secs: 0 }),
		);
	});

	it("reports a run that is refused because the schedule is busy", async () => {
		const user = userEvent.setup({ delay: null });
		vi.spyOn(schedulesApi, "list").mockResolvedValue(list([schedule()]));
		const run = vi.spyOn(schedulesApi, "run").mockRejectedValue(new ApiError(409, "schedule_busy", "The schedule is already running", "r1"));
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		await user.click(await screen.findByRole("button", { name: "Run now for Nightly restart" }));
		await waitFor(() => expect(run).toHaveBeenCalledWith("s1", "sch1"));
		expect(await screen.findByText("Could not run the schedule")).toBeInTheDocument();
		expect(screen.getByText("The schedule is already running")).toBeInTheDocument();
	});

	it("starts a run and points to the activity tab", async () => {
		const user = userEvent.setup({ delay: null });
		vi.spyOn(schedulesApi, "list").mockResolvedValue(list([schedule()]));
		vi.spyOn(schedulesApi, "run").mockResolvedValue({
			id: "run1",
			schedule_id: "sch1",
			scheduled_for: "2030-01-01T00:00:00Z",
			started_at: "2030-01-01T00:00:00Z",
			finished_at: null,
			outcome: "running",
			message: "",
			activity_id: "a1",
		});
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		await user.click(await screen.findByRole("button", { name: "Run now for Nightly restart" }));
		expect(await screen.findByText("Run started")).toBeInTheDocument();
	});

	it("is read-only without the edit permission", async () => {
		vi.spyOn(schedulesApi, "list").mockResolvedValue(list([schedule()]));
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit={false} />);
		expect(await screen.findByRole("rowheader", { name: /Nightly restart/ })).toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "New schedule" })).toBeNull();
		expect(screen.queryByRole("button", { name: "Run now for Nightly restart" })).toBeNull();
		expect(screen.queryByRole("button", { name: "Edit Nightly restart" })).toBeNull();
		expect(screen.queryByRole("button", { name: "Delete Nightly restart" })).toBeNull();
		expect(screen.queryByRole("switch", { name: "Enable Nightly restart" })).toBeNull();
		expect(screen.getByRole("button", { name: "Runs of Nightly restart" })).toBeInTheDocument();
	});

	it("hides the controls of a schedule whose action the caller may not run", async () => {
		vi.spyOn(schedulesApi, "list").mockResolvedValue(list([schedule({ params: null, warn_command_template: null })]));
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		expect(await screen.findByRole("rowheader", { name: /Nightly restart/ })).toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Run now for Nightly restart" })).toBeNull();
		expect(screen.queryByRole("button", { name: "Edit Nightly restart" })).toBeNull();
	});

	it("turns a schedule off and on with the whole schedule sent back", async () => {
		const user = userEvent.setup({ delay: null });
		vi.spyOn(schedulesApi, "list").mockResolvedValue(list([schedule()]));
		const replace = vi.spyOn(schedulesApi, "replace").mockResolvedValue(schedule({ enabled: false }));
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		await user.click(await screen.findByRole("switch", { name: "Enable Nightly restart" }));
		await waitFor(() => expect(replace).toHaveBeenCalledWith("s1", "sch1", expect.objectContaining({ name: "Nightly restart", enabled: false })));
	});

	it("edits a schedule from its current values", async () => {
		const user = userEvent.setup({ delay: null });
		vi.spyOn(schedulesApi, "list").mockResolvedValue(list([schedule()]));
		vi.spyOn(schedulesApi, "preview").mockResolvedValue({ tz: "UTC", next_runs: ["2030-01-02T04:00:00Z"] });
		const replace = vi.spyOn(schedulesApi, "replace").mockResolvedValue(schedule({ name: "Early restart" }));
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		await user.click(await screen.findByRole("button", { name: "Edit Nightly restart" }));
		const dialog = await screen.findByRole("dialog", { name: "Edit scheduled task" });
		const name = within(dialog).getByRole("textbox", { name: "Name" });
		expect(name).toHaveValue("Nightly restart");
		expect(await within(dialog).findByRole("list", { name: "Next runs" })).toBeInTheDocument();
		await user.clear(name);
		await user.type(name, "Early restart");
		await user.click(within(dialog).getByRole("button", { name: "Save" }));
		await waitFor(() => expect(replace).toHaveBeenCalledWith("s1", "sch1", expect.objectContaining({ name: "Early restart", schedule: "04:00" })));
	});

	it("shows why the next runs cannot be worked out", async () => {
		const user = userEvent.setup({ delay: null });
		vi.spyOn(schedulesApi, "list").mockResolvedValue(list([schedule()]));
		vi.spyOn(schedulesApi, "preview").mockRejectedValue(new ApiError(400, "validation", "That is not a time zone", "r1"));
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		await user.click(await screen.findByRole("button", { name: "Edit Nightly restart" }));
		expect(await screen.findByText("That is not a time zone")).toBeInTheDocument();
	});

	it("asks before it deletes a schedule", async () => {
		const user = userEvent.setup({ delay: null });
		vi.spyOn(schedulesApi, "list").mockResolvedValue(list([schedule()]));
		const remove = vi.spyOn(schedulesApi, "remove").mockResolvedValue();
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		await user.click(await screen.findByRole("button", { name: "Delete Nightly restart" }));
		expect(remove).not.toHaveBeenCalled();
		const dialog = await screen.findByRole("alertdialog");
		await user.click(within(dialog).getByRole("button", { name: "Delete" }));
		await waitFor(() => expect(remove).toHaveBeenCalledWith("s1", "sch1"));
	});

	it("lists the runs of a schedule and says when there are none", async () => {
		const user = userEvent.setup({ delay: null });
		vi.spyOn(schedulesApi, "list").mockResolvedValue(list([schedule(), schedule({ id: "sch2", name: "Log cleanup" })]));
		vi.spyOn(schedulesApi, "runs").mockImplementation(async (_server, id) =>
			id === "sch1"
				? [
						{
							id: "r1",
							schedule_id: "sch1",
							scheduled_for: "2030-01-01T04:00:00Z",
							started_at: "2030-01-01T04:00:01Z",
							finished_at: "2030-01-01T04:00:05Z",
							outcome: "failed",
							message: "The server was not running",
							activity_id: null,
						},
					]
				: [],
		);
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		await user.click(await screen.findByRole("button", { name: "Runs of Nightly restart" }));
		let dialog = await screen.findByRole("dialog", { name: "Runs of Nightly restart" });
		expect(await within(dialog).findByText("The server was not running")).toBeInTheDocument();
		expect(within(dialog).getByText("failed")).toBeInTheDocument();
		await user.keyboard("{Escape}");
		await user.click(screen.getByRole("button", { name: "Runs of Log cleanup" }));
		dialog = await screen.findByRole("dialog", { name: "Runs of Log cleanup" });
		expect(await within(dialog).findByText("No runs yet")).toBeInTheDocument();
	});

	it("blocks a new schedule once the limit is reached", async () => {
		vi.spyOn(schedulesApi, "list").mockResolvedValue({ items: [schedule()], limit: 1, default_tz: "UTC" });
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		await screen.findByRole("rowheader", { name: /Nightly restart/ });
		expect(screen.getByRole("button", { name: "New schedule" })).toBeDisabled();
	});

	it("explains a list that failed to load", async () => {
		vi.spyOn(schedulesApi, "list").mockRejectedValue(new ApiError(500, "internal", "Something broke", "r9"));
		await renderWithApp(<SchedulesPanel serverId="s1" canEdit />);
		expect(await screen.findByText("Something broke")).toBeInTheDocument();
	});
});
