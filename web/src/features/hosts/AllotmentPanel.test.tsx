import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { axeViolations } from "@/test/axe";
import { renderWithApp } from "@/test/renderApp";
import { AllotmentPanel, parseDraft } from "./AllotmentPanel";
import { type Allotment, hostsApi } from "./api";

function allotment(over: Partial<Allotment> = {}): Allotment {
	return {
		visibility: "private",
		max_servers: null,
		max_servers_per_user: 2,
		reserve_cpu_pct: 0,
		reserve_ram_mb: 512,
		reserve_disk_gb: 5,
		usage: { servers: 3, users: 2 },
		...over,
	};
}

afterEach(() => {
	vi.restoreAllMocks();
});

async function choosePublic(user: ReturnType<typeof userEvent.setup>) {
	await user.click(await screen.findByRole("combobox", { name: "Visibility" }));
	await user.click(await screen.findByRole("option", { name: /^Public/ }));
}

describe("AllotmentPanel", () => {
	it("shows the usage and edits the limits without a warning for a private host", async () => {
		const user = userEvent.setup();
		vi.spyOn(hostsApi, "allotment").mockResolvedValue(allotment());
		const save = vi.spyOn(hostsApi, "setAllotment").mockResolvedValue(allotment({ max_servers: 8 }));
		const { container } = await renderWithApp(<AllotmentPanel hostId="h1" />);
		expect(await screen.findByText(/3 servers from 2 accounts/)).toBeInTheDocument();
		expect(screen.queryByRole("note")).not.toBeInTheDocument();
		expect(await axeViolations(container)).toEqual([]);

		await user.type(screen.getByLabelText("Most servers on the host"), "8");
		await user.click(screen.getByRole("button", { name: "Save" }));
		await waitFor(() =>
			expect(save).toHaveBeenCalledWith("h1", {
				visibility: "private",
				max_servers: 8,
				max_servers_per_user: 2,
				reserve_cpu_pct: 0,
				reserve_ram_mb: 512,
				reserve_disk_gb: 5,
				confirm_public: false,
			}),
		);
		expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();
	});

	it("asks to confirm the trust warning before making a host public", async () => {
		const user = userEvent.setup();
		vi.spyOn(hostsApi, "allotment").mockResolvedValue(allotment());
		const save = vi.spyOn(hostsApi, "setAllotment").mockResolvedValue(allotment({ visibility: "public" }));
		await renderWithApp(<AllotmentPanel hostId="h1" />);
		await choosePublic(user);
		await user.click(screen.getByRole("button", { name: "Save" }));

		const dialog = await screen.findByRole("alertdialog", { name: "Make this host public?" });
		expect(within(dialog).getByText(/trust boundary/)).toBeInTheDocument();
		expect(save).not.toHaveBeenCalled();

		await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
		expect(save).not.toHaveBeenCalled();

		await user.click(screen.getByRole("button", { name: "Save" }));
		await user.click(within(await screen.findByRole("alertdialog")).getByRole("button", { name: "Make public" }));
		await waitFor(() => expect(save).toHaveBeenCalledWith("h1", expect.objectContaining({ visibility: "public", confirm_public: true })));
		expect(await screen.findByRole("note")).toHaveTextContent(/trust boundary/);
	});

	it("keeps the warning visible while the host is public and blocks invalid numbers", async () => {
		const user = userEvent.setup();
		vi.spyOn(hostsApi, "allotment").mockResolvedValue(allotment({ visibility: "public" }));
		const save = vi.spyOn(hostsApi, "setAllotment");
		await renderWithApp(<AllotmentPanel hostId="h1" />);
		expect(await screen.findByRole("note")).toHaveTextContent(/trust boundary/);
		const cpu = screen.getByLabelText("CPU kept free (%)");
		await user.clear(cpu);
		await user.type(cpu, "101");
		expect(screen.getByText(/CPU: a whole number from 0 to 100/)).toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Save" })).toBeDisabled();
		expect(save).not.toHaveBeenCalled();
	});
});

describe("parseDraft", () => {
	const base = { visibility: "private", maxServers: "", maxPerUser: "", cpu: "0", ram: "0", disk: "0" };

	it("reads an empty limit as no limit", () => {
		expect(parseDraft(base)).toMatchObject({ ok: true, change: { max_servers: null, max_servers_per_user: null } });
	});

	it("names each field that is out of range", () => {
		const parsed = parseDraft({ ...base, maxServers: "0", ram: "-1", disk: "x" });
		expect(parsed.ok).toBe(false);
		if (!parsed.ok) {
			expect(Object.keys(parsed.errors).sort()).toEqual(["disk", "maxServers", "ram"]);
		}
	});
});
