import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Button } from "@/components/ui";
import { renderWithApp } from "@/test/renderApp";
import { type GameFile, gamesApi } from "./api";
import { VersionFilesDialog } from "./VersionFilesDialog";

function file(overrides: Partial<GameFile>): GameFile {
	return {
		id: "f1",
		created_at: "2026-01-01T00:00:00Z",
		filename: "server-1.0.zip",
		format: "zip",
		game_id: "g1",
		os: "",
		is_current: true,
		notes: "",
		sha256: "a".repeat(64),
		size: 2048,
		uploaded_by: "u1",
		version: "1.0",
		...overrides,
	};
}

describe("VersionFilesDialog", () => {
	afterEach(() => vi.restoreAllMocks());

	it("uploads a file with its version and shows the hash the server computed", async () => {
		const files = [file({})];
		vi.spyOn(gamesApi, "files").mockImplementation(async () => files);
		const uploaded = file({ id: "f2", filename: "server-2.0.zip", version: "2.0", is_current: true, sha256: "b".repeat(64) });
		const upload = vi.spyOn(gamesApi, "upload").mockImplementation(async (_id, _input, onProgress) => {
			onProgress(0.5);
			return uploaded;
		});
		await renderWithApp(<VersionFilesDialog gameId="g1" trigger={<Button>Manage version files</Button>} />);
		await userEvent.click(await screen.findByRole("button", { name: "Manage version files" }));
		await screen.findByText("server-1.0.zip");

		await userEvent.type(screen.getByLabelText("Version"), "2.0");
		await userEvent.upload(screen.getByLabelText("File"), new File(["data"], "server-2.0.zip"));
		await userEvent.click(screen.getByRole("button", { name: "Upload" }));

		expect(upload).toHaveBeenCalledWith("g1", expect.objectContaining({ version: "2.0", makeCurrent: true }), expect.any(Function));
		expect(await screen.findByText(/SHA-256 computed by the server/)).toHaveTextContent("b".repeat(64));
	});

	it("uploads a file for the hosts of one system and names it in the list", async () => {
		vi.spyOn(gamesApi, "files").mockResolvedValue([file({ os: "linux" })]);
		const upload = vi.spyOn(gamesApi, "upload").mockResolvedValue(file({ id: "f2", os: "windows" }));
		await renderWithApp(<VersionFilesDialog gameId="g1" trigger={<Button>Manage version files</Button>} />);
		await userEvent.click(await screen.findByRole("button", { name: "Manage version files" }));
		const row = (await screen.findByRole("rowheader", { name: /^1\.0/ })).closest("tr") as HTMLElement;
		expect(within(row).getByText("Linux")).toBeInTheDocument();

		await userEvent.type(screen.getByLabelText("Version"), "2.0");
		await userEvent.upload(screen.getByLabelText("File"), new File(["data"], "server.zip"));
		await userEvent.click(screen.getByRole("combobox", { name: "Hosts" }));
		await userEvent.click(await screen.findByRole("option", { name: "Windows" }));
		await userEvent.click(screen.getByRole("button", { name: "Upload" }));
		expect(upload).toHaveBeenCalledWith("g1", expect.objectContaining({ os: "windows" }), expect.any(Function));
	});

	it("moves the current badge when another file is set current", async () => {
		const state = [file({ id: "f1", version: "1.0", is_current: true }), file({ id: "f2", version: "2.0", filename: "server-2.0.zip", is_current: false })];
		vi.spyOn(gamesApi, "files").mockImplementation(async () => state.map((entry) => ({ ...entry })));
		const patch = vi.spyOn(gamesApi, "patchFile").mockImplementation(async (_id, fileId) => {
			for (const entry of state) {
				entry.is_current = entry.id === fileId;
			}
			return { ...(state.find((entry) => entry.id === fileId) as GameFile) };
		});
		await renderWithApp(<VersionFilesDialog gameId="g1" trigger={<Button>Manage version files</Button>} />);
		await userEvent.click(await screen.findByRole("button", { name: "Manage version files" }));
		const secondRow = (await screen.findByRole("rowheader", { name: /^2\.0/ })).closest("tr") as HTMLElement;
		expect(within(secondRow).queryByText("Current")).not.toBeInTheDocument();

		await userEvent.click(within(secondRow).getByRole("button", { name: "Set 2.0 as current" }));

		expect(patch).toHaveBeenCalledWith("g1", "f2", { current: true });
		const refreshed = (await screen.findByRole("rowheader", { name: /^2\.0/ })).closest("tr") as HTMLElement;
		expect(await within(refreshed).findByText("Current")).toBeInTheDocument();
		const first = screen.getByRole("rowheader", { name: /^1\.0/ }).closest("tr") as HTMLElement;
		expect(within(first).queryByText("Current")).not.toBeInTheDocument();
	});
});
