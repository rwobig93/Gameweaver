import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithApp } from "@/test/renderApp";
import { type HostDetail, hostsApi } from "./api";
import { WovenUpdateAction } from "./WovenUpdateAction";
import { type Activity, wovenUpdateApi } from "./wovenUpdate";

function host(update: Partial<HostDetail["update"]>): HostDetail {
	return {
		id: "h1",
		name: "Box",
		status: "online",
		woven_version: "1.2.0",
		update: {
			state: "available",
			version: "1.3.0",
			source: "server",
			reason: null,
			previously_failed: false,
			fallback: false,
			fallback_reason: null,
			notes_url: null,
			...update,
		},
	} as HostDetail;
}

function activity(over: Partial<Activity> = {}): Activity {
	return {
		id: "c1",
		kind: "woven_update",
		host_id: "h1",
		host_name: null,
		server_id: null,
		server_name: null,
		state: "running",
		attempt: 1,
		max_attempts: 1,
		phase: "downloading",
		percent: 40,
		message: null,
		error_code: null,
		actor_id: null,
		target_id: null,
		cancelable: false,
		completed_after_expiry: false,
		created_at: "2026-12-20T10:00:00Z",
		started_at: null,
		finished_at: null,
		updated_at: "2026-12-20T10:00:00Z",
		...over,
	};
}

function canManage(manage: boolean) {
	vi.spyOn(hostsApi, "permissions").mockResolvedValue({ owner: false, admin: manage, verbs: manage ? [] : ["host.view"] });
}

describe("WovenUpdateAction", () => {
	it("confirms that servers stay up, pushes the target and follows the progress", async () => {
		const user = userEvent.setup();
		canManage(true);
		const push = vi.spyOn(wovenUpdateApi, "push").mockResolvedValue({ host_id: "h1", command_id: "c1", version: "1.3.0", source: "server" });
		vi.spyOn(wovenUpdateApi, "activity").mockResolvedValue(activity());
		await renderWithApp(<WovenUpdateAction host={host({})} />);

		await user.click(await screen.findByRole("button", { name: "Update Woven to 1.3.0" }));
		const dialog = await screen.findByRole("alertdialog");
		expect(within(dialog).getByText(/Running game servers stay up/)).toBeInTheDocument();
		expect(within(dialog).queryByText(/latest release/)).not.toBeInTheDocument();
		await user.click(within(dialog).getByRole("button", { name: "Update Woven" }));
		await waitFor(() => expect(push).toHaveBeenCalledWith("h1", "1.3.0", false));
		expect(await screen.findByText("Downloading")).toBeInTheDocument();
	});

	it("shows the fallback notice with the bundle's reason", async () => {
		const user = userEvent.setup();
		canManage(true);
		await renderWithApp(<WovenUpdateAction host={host({ source: "release", fallback: true, fallback_reason: "bundle_missing" })} />);
		await user.click(await screen.findByRole("button", { name: "Update Woven to 1.3.0" }));
		const dialog = await screen.findByRole("alertdialog");
		expect(within(dialog).getByText(/bundled Woven cannot be used \(bundle_missing\)/)).toBeInTheDocument();
	});

	it("links the release notes from the confirm dialog and hides unsafe or missing links", async () => {
		const user = userEvent.setup();
		canManage(true);
		const notes = "https://example.invalid/gameweaver/releases/1.3.0";
		const { unmount } = await renderWithApp(<WovenUpdateAction host={host({ notes_url: notes })} />);
		await user.click(await screen.findByRole("button", { name: "Update Woven to 1.3.0" }));
		const link = within(await screen.findByRole("alertdialog")).getByRole("link", { name: /Release notes for 1\.3\.0/ });
		expect(link).toHaveAttribute("href", notes);
		expect(link).toHaveAttribute("target", "_blank");
		expect(link).toHaveAttribute("rel", "noopener noreferrer");
		unmount();
		for (const notesUrl of [null, "javascript:alert(1)"]) {
			const view = await renderWithApp(<WovenUpdateAction host={host({ notes_url: notesUrl })} />);
			await user.click(await screen.findByRole("button", { name: "Update Woven to 1.3.0" }));
			expect(within(await screen.findByRole("alertdialog")).queryByRole("link")).not.toBeInTheDocument();
			view.unmount();
		}
	});

	it("needs an extra confirmation for a version the host already failed", async () => {
		const user = userEvent.setup();
		canManage(true);
		const push = vi.spyOn(wovenUpdateApi, "push").mockResolvedValue({ host_id: "h1", command_id: "c1", version: "1.3.0", source: "server" });
		vi.spyOn(wovenUpdateApi, "activity").mockResolvedValue(activity({ state: "succeeded" }));
		await renderWithApp(<WovenUpdateAction host={host({ previously_failed: true })} />);
		await user.click(await screen.findByRole("button", { name: "Update Woven to 1.3.0" }));
		const dialog = await screen.findByRole("alertdialog");
		const confirm = within(dialog).getByRole("button", { name: "Update Woven" });
		expect(confirm).toBeDisabled();
		await user.click(within(dialog).getByRole("switch", { name: "Try this version again" }));
		await user.click(confirm);
		await waitFor(() => expect(push).toHaveBeenCalledWith("h1", "1.3.0", true));
		expect(await screen.findByText("Woven updated")).toBeInTheDocument();
	});

	it("explains why no update is offered and shows no action without host.manage", async () => {
		canManage(false);
		const { unmount } = await renderWithApp(<WovenUpdateAction host={host({ state: "unavailable", version: null, reason: "unmanaged_install" })} />);
		expect(await screen.findByText(/cannot update itself/)).toBeInTheDocument();
		unmount();
		await renderWithApp(<WovenUpdateAction host={host({})} />);
		expect(await screen.findByText("Woven 1.3.0 available")).toBeInTheDocument();
		expect(screen.queryByRole("button", { name: /Update Woven/ })).not.toBeInTheDocument();
	});
});
