import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { Toaster } from "@/components/ui";
import { catalogApi } from "@/features/games/catalogApi";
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
	acceptances: [{ kind: "eula", required: true, url: "https://example.test/eula" }],
	passwords: [],
	name: null,
	variables: [],
	currency: null,
	settings: [{ name: "max_players", label: "Max players", unit: null, min: 1, max: 100, default: 20, game_default: null, required: true, advanced: false }],
};
const CREATED = { server: { id: "s1", version: 1 }, activity_id: "a1" } as unknown as CreateAccepted;
const PASSWORD = crypto.randomUUID();
// No pause between events, and text is pasted: per-key typing made the long walks time out on a busy runner
let user: ReturnType<typeof userEvent.setup>;

async function enter(field: HTMLElement, text: string): Promise<void> {
	await user.clear(field);
	await user.paste(text);
}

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
	await user.click(screen.getByRole("button", { name: "Next" }));
}

async function toAccess(): Promise<void> {
	await user.click(await screen.findByRole("radio", { name: /Minecraft/ }));
	await next();
	await user.click(await screen.findByRole("radio", { name: /Alpha/ }));
	await next();
	await enter(await screen.findByLabelText(/Max players/), "16");
	await next();
}

describe("CreateWizard", () => {
	beforeEach(() => {
		user = userEvent.setup({ delay: null });
		sessionStorage.clear();
		push.mockReset();
		vi.spyOn(wizardApi, "games").mockResolvedValue([GAME]);
		vi.spyOn(wizardApi, "sharedProfiles").mockResolvedValue([]);
		vi.spyOn(wizardApi, "options").mockResolvedValue(OPTIONS);
		vi.spyOn(catalogApi, "entries").mockResolvedValue([]);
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

	it("marks a game whose catalog entry nobody ran", async () => {
		vi.mocked(catalogApi.entries).mockResolvedValue([{ id: "minecraft-java", tested: false } as never]);
		vi.mocked(wizardApi.games).mockResolvedValue([{ ...GAME, catalog_entry_id: "minecraft-java" }]);
		renderWizard();
		expect(await screen.findByText("Untested")).toBeInTheDocument();
		expect(screen.getByText(/nobody has run a server/)).toBeInTheDocument();
	});

	it("shows an unavailable host with its reason and does not let it be selected", async () => {
		renderWizard();
		await user.click(await screen.findByRole("radio", { name: /Minecraft/ }));
		await next();
		const beta = await screen.findByRole("radio", { name: /Beta/ });
		expect(beta).toBeDisabled();
		expect(beta).toHaveAccessibleDescription("offlineLinux The host is offline");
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
		await user.click(await screen.findByRole("radio", { name: /Minecraft/ }));
		await next();
		expect(await screen.findByRole("radio", { name: /Alpha/ })).toHaveAccessibleDescription("onlineWindows Minecraft does not run on Windows");
		expect(screen.getByRole("radio", { name: /Beta/ })).toHaveAccessibleDescription(
			"pending Minecraft needs Linux, and this host has not reported its system yet",
		);
		expect(screen.getByText("Add a Linux host, or choose another game")).toBeInTheDocument();
		expect(await axeViolations(container)).toEqual([]);
	});

	it("fills the required settings with their defaults as values, with initial memory in view", async () => {
		const memory = { unit: "MB", min: 64, max: 8192, game_default: null, required: true, advanced: false };
		vi.spyOn(wizardApi, "options").mockResolvedValue({
			...OPTIONS,
			settings: [
				...OPTIONS.settings,
				{ ...memory, name: "memory_max_mb", label: "Memory limit", default: 2048 },
				{ ...memory, name: "memory_min_mb", label: "Initial memory", default: 1024 },
			],
		});
		renderWizard();
		await user.click(await screen.findByRole("radio", { name: /Minecraft/ }));
		await next();
		await user.click(await screen.findByRole("radio", { name: /Alpha/ }));
		await next();
		expect(await screen.findByLabelText(/Max players/)).toHaveValue("20");
		expect(screen.getByLabelText(/Memory limit/)).toHaveValue("2048");
		expect(screen.getByLabelText(/Initial memory/)).toHaveValue("1024");
		expect(screen.queryByText("Advanced")).not.toBeInTheDocument();
		await user.clear(screen.getByLabelText(/Initial memory/));
		await next();
		expect(await screen.findByRole("alert")).toHaveTextContent("Enter initial memory");
	});

	it("asks for the named values of the game as plain text and sends them", async () => {
		const create = vi.spyOn(wizardApi, "create").mockResolvedValue(CREATED);
		const variables = [
			{ name: "address", label: "Host address", choices: [], help: "Players connect to it", url: "https://example.test/address" },
			{ name: "region", label: "Region", choices: ["EU", "US"], help: null, url: null },
		];
		vi.spyOn(wizardApi, "options").mockResolvedValue({ ...OPTIONS, acceptances: [], variables });
		const { container } = renderWizard();
		await user.click(await screen.findByRole("radio", { name: /Minecraft/ }));
		await next();
		await user.click(await screen.findByRole("radio", { name: /Alpha/ }));
		await next();
		const field = await screen.findByLabelText(/Host address/);
		expect(field).not.toHaveAttribute("type", "password");
		expect(await axeViolations(container)).toEqual([]);
		await next();
		expect(await screen.findByRole("alert")).toHaveTextContent("The game does not start without it");
		await enter(field, "192.0.2.10");
		await user.click(screen.getByRole("combobox", { name: /Region/ }));
		await user.click(await screen.findByRole("option", { name: "EU" }));
		await next();
		await enter(await screen.findByLabelText(/Server name/), "Alpha one");
		await next();
		expect(await screen.findByText("192.0.2.10")).toBeInTheDocument();
		await user.click(screen.getByRole("button", { name: "Create" }));
		await waitFor(() => expect(create).toHaveBeenCalled());
		expect(create.mock.calls[0]?.[0].variables).toEqual({ address: "192.0.2.10", region: "EU" });
	});

	it("walks every step and creates and starts the server", async () => {
		const create = vi.spyOn(wizardApi, "create").mockResolvedValue(CREATED);
		const start = vi.spyOn(wizardApi, "start").mockResolvedValue();
		renderWizard();
		await toAccess();
		await enter(await screen.findByLabelText("Server name"), "  Survival ");
		await enter(screen.getByLabelText("Join password"), PASSWORD);
		await next();
		await user.click(await screen.findByLabelText(/I accept the end user license agreement/));
		await user.click(screen.getByRole("button", { name: "Create and start" }));
		await waitFor(() => expect(push).toHaveBeenCalledWith("/servers/s1?tab=activity"));
		expect(create).toHaveBeenCalledTimes(1);
		const [body, key] = create.mock.calls[0] ?? [];
		expect(body).toMatchObject({ name: "Survival", host_id: "h1", game_id: "g1", eula_accepted: true, password: PASSWORD, max_players: 16 });
		expect(key).toMatch(/^[0-9a-f-]{36}$/);
		expect(start).toHaveBeenCalledWith("s1");
		expect(sessionStorage.length).toBe(0);
	});

	it("does not create a Minecraft-style server without the license acceptance", async () => {
		const create = vi.spyOn(wizardApi, "create").mockResolvedValue(CREATED);
		renderWizard();
		await toAccess();
		await enter(await screen.findByLabelText("Server name"), "Survival");
		await next();
		await user.click(await screen.findByRole("button", { name: "Create" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("Accept the end user license agreement");
		expect(screen.getByRole("link", { name: /Read the license agreement/ })).toHaveAttribute("href", "https://example.test/eula");
		expect(create).not.toHaveBeenCalled();
	});

	it("sends one request for a double click", async () => {
		let release: (value: CreateAccepted) => void = () => undefined;
		const create = vi.spyOn(wizardApi, "create").mockReturnValue(new Promise((resolve) => (release = resolve)));
		renderWizard();
		await toAccess();
		await enter(await screen.findByLabelText("Server name"), "Survival");
		await next();
		await user.click(await screen.findByLabelText(/I accept the end user license agreement/));
		const button = screen.getByRole("button", { name: "Create" });
		await user.dblClick(button);
		expect(create).toHaveBeenCalledTimes(1);
		release(CREATED);
		await waitFor(() => expect(push).toHaveBeenCalled());
	});

	it("restores the step and values after a refresh without the passwords", async () => {
		const first = renderWizard();
		await toAccess();
		await enter(await screen.findByLabelText("Server name"), "Survival");
		await enter(screen.getByLabelText("Join password"), PASSWORD);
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
		await enter(await screen.findByLabelText("Server name"), "Survival");
		await next();
		await user.click(await screen.findByLabelText(/I accept the end user license agreement/));
		await user.click(screen.getByRole("button", { name: "Create" }));
		expect(await screen.findByRole("alert")).toHaveTextContent("no free ports are left");
		expect(screen.getByRole("button", { name: "Create" })).toBeEnabled();
	});
});
