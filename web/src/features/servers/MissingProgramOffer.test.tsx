import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { discoveryApi } from "@/features/profiles/discoveryApi";
import { axeViolations } from "@/test/axe";
import { renderWithApp } from "@/test/renderApp";
import { fakeSession } from "@/test/session";
import { MissingProgramOffer } from "./MissingProgramOffer";

const OVERVIEW = {
	reports: [
		{
			id: "r1",
			server_id: "s1",
			state: "pending",
			missing_programs: [{ step: "game", path: "server.sh" }],
			executables: [{ path: "bin/server", confidence: 90, reasons: [], interpreter: null, suggested_key: "game" }],
		},
	],
};

const MANAGER = fakeSession({ verbs: ["game.manage"] });

describe("MissingProgramOffer", () => {
	beforeEach(() => vi.spyOn(discoveryApi, "overview").mockResolvedValue(OVERVIEW as never));
	afterEach(() => vi.restoreAllMocks());

	it("previews the found program and changes it after a confirmation", async () => {
		const diff = { profile_kind: "server", profile_version: 2, program: { step: "game", before: "server.sh", after: "bin/server" } };
		vi.spyOn(discoveryApi, "preview").mockResolvedValue(diff as never);
		const accept = vi.spyOn(discoveryApi, "accept").mockResolvedValue();
		await renderWithApp(<MissingProgramOffer serverId="s1" gameId="g1" linked canEditServer />, "/", MANAGER);
		await userEvent.click(await screen.findByRole("combobox", { name: "Program for the step game" }));
		await userEvent.click(await screen.findByRole("option", { name: "bin/server" }));
		expect(await axeViolations(screen.getByRole("note"))).toEqual([]);
		await userEvent.click(screen.getByRole("button", { name: "Review change for game" }));
		expect(await screen.findByText("Only this server changes, through its own profile.")).toBeInTheDocument();
		expect(accept).not.toHaveBeenCalled();
		await userEvent.click(screen.getByRole("button", { name: "Change program" }));
		expect(accept).toHaveBeenCalledWith("g1", "r1", { launch: null, configs: [], program: { step: "game", path: "bin/server" } }, 2);
	});

	it.each([
		["without the permission to change games", fakeSession(), true],
		["without the permission to edit the server of a linked game", MANAGER, false],
	])("offers nothing %s", async (_, session, canEditServer) => {
		await renderWithApp(<MissingProgramOffer serverId="s1" gameId="g1" linked canEditServer={canEditServer} />, "/", session);
		expect(screen.queryByRole("note")).not.toBeInTheDocument();
		expect(discoveryApi.overview).not.toHaveBeenCalled();
	});
});
