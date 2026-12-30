import { screen } from "@testing-library/react";
import { renderWithApp } from "@/test/renderApp";
import { fakeSession } from "@/test/session";
import { backupsApi } from "../api";
import { BackupsTab } from "./BackupsTab";

const SERVER = { id: "s1", name: "One", deleting: false, desired_state: "running", actual_state: "running" };
const BACKUP = {
	id: "b1",
	kind: "manual",
	status: "ready",
	size: 1,
	note: "",
	error: null,
	skipped: [],
	skipped_total: 0,
	unsent: [],
	created_at: "2026-01-01T00:00:00Z",
};
const WARNING = "The game did not get save-off, save-all flush, so the latest changes may be missing";

describe("BackupsTab", () => {
	afterEach(() => vi.restoreAllMocks());

	it.each([
		["says when a save command did not reach the game", ["save-off", "save-all flush"], 1],
		["says nothing when every save command did", [], 0],
	])("%s", async (_, commands, shown) => {
		const unsent = commands.map((command) => ({ step: "game", command, reason: "not_running" }));
		vi.spyOn(backupsApi, "list").mockResolvedValue([{ ...BACKUP, unsent }] as never);
		await renderWithApp(<BackupsTab server={SERVER as never} canWrite={false} />, "/", fakeSession());
		expect(await screen.findByText("Manual")).toBeInTheDocument();
		expect(screen.queryAllByText(WARNING)).toHaveLength(shown);
	});
});
