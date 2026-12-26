import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { rolesApi } from "@/features/admin/roles/api";
import { renderWithApp } from "@/test/renderApp";
import { accountApi } from "./api";
import { TokensPanel } from "./TokensPanel";

describe("TokensPanel", () => {
	afterEach(() => vi.restoreAllMocks());

	it("names each permission the account holds by what it allows, with its id beside it", async () => {
		vi.spyOn(accountApi, "tokens").mockResolvedValue([]);
		vi.spyOn(rolesApi, "catalog").mockResolvedValue({
			levels: [],
			verbs: [
				{ verb: "server.start", description: "Start game servers", group: "Servers", scopes: ["server"] },
				{ verb: "host.manage", description: "Change hosts", group: "Hosts", scopes: ["host"] },
			],
		});
		await renderWithApp(<TokensPanel verbs={["server.start"]} />);
		const box = await screen.findByRole("checkbox", { name: "Start game servers" });
		expect(box).toHaveAccessibleDescription("server.start");
		expect(screen.queryByRole("checkbox", { name: "Change hosts" })).not.toBeInTheDocument();
		await userEvent.type(screen.getByLabelText("Token name"), "backup job");
		await userEvent.click(box);
		expect(screen.getByRole("button", { name: "Create token" })).toBeEnabled();
	});
});
