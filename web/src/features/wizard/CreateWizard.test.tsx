import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Toaster } from "@/components/ui";
import { axeViolations } from "@/test/axe";
import { type CreateAccepted, type CreateOptions, type GameView, wizardApi } from "./api";
import { CreateWizard } from "./CreateWizard";

const push = vi.fn();
vi.mock("@tanstack/react-router", () => ({ useRouter: () => ({ history: { push } }) }));

const GAME = {
	id: "g1",
	name: "Minecraft",
	supports_linux: true,
	supports_windows: true,
	store_url: "",
	cover_image: { url: null, source: null, custom_type: null },
} as GameView;
const OPTIONS: CreateOptions = {
	hosts: [
		{ id: "h1", name: "Alpha", os: "linux", status: "online", eligible: true, reason: null, cost: 0, affordable: true },
		{ id: "h2", name: "Beta", os: "linux", status: "offline", eligible: false, reason: "offline", cost: 0, affordable: true },
	],
	ports: { state: "ports", ports: [{ role: "game", port: 25565, transports: ["tcp"] }] },
	acceptances: [{ kind: "eula", required: true }],
	currency: null,
	settings: [{ name: "max_players", label: "Max players", unit: null, min: 1, max: 100, default: 20, required: true, advanced: false }],
};
const CREATED = { server: { id: "s1", version: 1 }, activity_id: "a1" } as unknown as CreateAccepted;
const PASSWORD = crypto.randomUUID();

function renderWizard() {
	const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } });
	return render(
		<QueryClientProvider client={client}>
			<Toaster>
				<CreateWizard userId="u1" />
			</Toaster>
		</QueryClientProvider>,
	);
}

async function next(): Promise<void> {
	await userEvent.click(screen.getByRole("button", { name: "Next" }));
}

async function toAccess(): Promise<void> {
	await userEvent.click(await screen.findByRole("radio", { name: /Minecraft/ }));
	await next();
	await userEvent.click(await screen.findByRole("radio", { name: /Alpha/ }));
	await next();
	await userEvent.type(await screen.findByLabelText(/Max players/), "16");
	await next();
}

describe("CreateWizard", () => {
	beforeEach(() => {
		sessionStorage.clear();
		push.mockReset();
		vi.spyOn(wizardApi, "games").mockResolvedValue([GAME]);
		vi.spyOn(wizardApi, "sharedProfiles").mockResolvedValue([]);
		vi.spyOn(wizardApi, "options").mockResolvedValue(OPTIONS);
	});
	afterEach(() => vi.restoreAllMocks());

	it("blocks Next until a game is chosen and moves focus to the error", async () => {
		const { container } = renderWizard();
		await screen.findByRole("radio", { name: /Minecraft/ });
		await next();
		expect(await screen.findByRole("alert")).toHaveTextContent("Choose a game");
		expect(screen.getByRole("radiogroup", { name: "Game" })).toHaveFocus();
		expect(await axeViolations(container)).toEqual([]);
	});

	it("shows an unavailable host with its reason and does not let it be selected", async () => {
		renderWizard();
		await userEvent.click(await screen.findByRole("radio", { name: /Minecraft/ }));
		await next();
		const beta = await screen.findByRole("radio", { name: /Beta/ });
		expect(beta).toBeDisabled();
		expect(beta).toHaveAccessibleDescription("The host is offline");
		expect(screen.getByRole("radio", { name: /Alpha/ })).toBeEnabled();
	});

	it("says why each host does not fit the system of the game and what to do when none does", async () => {
		vi.spyOn(wizardApi, "games").mockResolvedValue([{ ...GAME, supports_windows: false }]);
		vi.spyOn(wizardApi, "options").mockResolvedValue({
			...OPTIONS,
			hosts: [
				{ id: "h1", name: "Alpha", os: "windows", status: "online", eligible: false, reason: "os_unsupported", cost: 0, affordable: true },
				{ id: "h2", name: "Beta", os: "", status: "pending", eligible: false, reason: "os_unknown", cost: 0, affordable: true },
			],
		});
		const { container } = renderWizard();
		await userEvent.click(await screen.findByRole("radio", { name: /Minecraft/ }));
		await next();
		expect(await screen.findByRole("radio", { name: /Alpha/ })).toHaveAccessibleDescription("Minecraft does not run on Windows");
		expect(screen.getByRole("radio", { name: /Beta/ })).toHaveAccessibleDescription("Minecraft needs Linux, and this host has not reported its system yet");
		expect(screen.getByText("Add a Linux host, or choose another game")).toBeInTheDocument();
		expect(await axeViolations(container)).toEqual([]);
	});

	it("walks every step and creates and starts the server", async () => {
		const create = vi.spyOn(wizardApi, "create").mockResolvedValue(CREATED);
		const start = vi.spyOn(wizardApi, "start").mockResolvedValue();
		renderWizard();
		await toAccess();
		await userEvent.type(await screen.findByLabelText("Server name"), "  Survival ");
		await userEvent.type(screen.getByLabelText("Join password"), PASSWORD);
		await next();
		await userEvent.click(await screen.findByLabelText(/I accept the end user licence agreement/));
		await userEvent.click(screen.getByRole("button", { name: "Create and start" }));
		await waitFor(() => expect(push).toHaveBeenCalledWith("/servers/s1?tab=activity"));
		expect(create).toHaveBeenCalledTimes(1);
		const [body, key] = create.mock.calls[0] ?? [];
		expect(body).toMatchObject({ name: "Survival", host_id: "h1", game_id: "g1", eula_accepted: true, password: PASSWORD, max_players: 16 });
		expect(key).toMatch(/^[0-9a-f-]{36}$/);
		expect(start).toHaveBeenCalledWith("s1");
		expect(sessionStorage.length).toBe(0);
	});

	it("does not create a Minecraft-style server without the licence acceptance", async () => {
		const create = vi.spyOn(wizardApi, "create").mockResolvedValue(CREATED);
		renderWizard();
		await toAccess();
		await userEvent.type(await screen.findByLabelText("Server name"), "Survival");
		await next();
		await userEvent.click(await screen.findByRole("button", { name: "Create" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("Accept the end user licence agreement");
		expect(create).not.toHaveBeenCalled();
	});

	it("sends one request for a double click", async () => {
		let release: (value: CreateAccepted) => void = () => undefined;
		const create = vi.spyOn(wizardApi, "create").mockReturnValue(new Promise((resolve) => (release = resolve)));
		renderWizard();
		await toAccess();
		await userEvent.type(await screen.findByLabelText("Server name"), "Survival");
		await next();
		await userEvent.click(await screen.findByLabelText(/I accept the end user licence agreement/));
		const button = screen.getByRole("button", { name: "Create" });
		await userEvent.dblClick(button);
		expect(create).toHaveBeenCalledTimes(1);
		release(CREATED);
		await waitFor(() => expect(push).toHaveBeenCalled());
	});

	it("restores the step and values after a refresh without the passwords", async () => {
		const first = renderWizard();
		await toAccess();
		await userEvent.type(await screen.findByLabelText("Server name"), "Survival");
		await userEvent.type(screen.getByLabelText("Join password"), PASSWORD);
		expect(JSON.stringify({ ...sessionStorage })).not.toContain(PASSWORD);
		first.unmount();

		renderWizard();
		expect(await screen.findByRole("heading", { name: /Credentials and ports/ })).toBeInTheDocument();
		expect(await screen.findByLabelText("Server name")).toHaveValue("Survival");
		expect(screen.getByLabelText("Join password")).toHaveValue("");
	});

	it("shows the server's refusal and lets the user retry", async () => {
		const { ApiError } = await import("@/lib/api/errors");
		vi.spyOn(wizardApi, "create").mockRejectedValue(new ApiError(409, "ports_exhausted", "no free ports are left", "r1"));
		renderWizard();
		await toAccess();
		await userEvent.type(await screen.findByLabelText("Server name"), "Survival");
		await next();
		await userEvent.click(await screen.findByLabelText(/I accept the end user licence agreement/));
		await userEvent.click(screen.getByRole("button", { name: "Create" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("no free ports are left");
		expect(screen.getByRole("button", { name: "Create" })).toBeEnabled();
	});
});
