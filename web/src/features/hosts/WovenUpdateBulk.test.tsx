import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { renderWithApp } from "@/test/renderApp";
import type { HostSummary } from "./api";
import { WovenUpdateBulk } from "./WovenUpdateBulk";

function host(id: string, notes: string | null): HostSummary {
	return {
		id,
		name: `Box ${id}`,
		woven_version: "1.2.0",
		update_available: true,
		update: {
			state: "available",
			version: "1.3.0",
			source: "server",
			reason: null,
			previously_failed: false,
			fallback: false,
			fallback_reason: null,
			notes_url: notes,
		},
	} as HostSummary;
}

describe("WovenUpdateBulk", () => {
	it("shows one release notes link per target version when the manifest has notes", async () => {
		const user = userEvent.setup();
		const notes = "https://example.invalid/gameweaver/releases/1.3.0";
		await renderWithApp(<WovenUpdateBulk hosts={[host("a", notes), host("b", notes)]} />);
		await user.click(await screen.findByRole("button", { name: "Update Woven" }));
		const dialog = await screen.findByRole("dialog");
		const links = within(dialog).getAllByRole("link", { name: /Release notes for 1\.3\.0/ });
		expect(links).toHaveLength(1);
		expect(links[0]).toHaveAttribute("href", notes);
		expect(links[0]).toHaveAttribute("rel", "noopener noreferrer");
		expect(links[0]).toHaveAttribute("target", "_blank");
	});

	it("shows no link without notes", async () => {
		const user = userEvent.setup();
		await renderWithApp(<WovenUpdateBulk hosts={[host("a", null)]} />);
		await user.click(await screen.findByRole("button", { name: "Update Woven" }));
		expect(within(await screen.findByRole("dialog")).queryByRole("link")).not.toBeInTheDocument();
	});
});
