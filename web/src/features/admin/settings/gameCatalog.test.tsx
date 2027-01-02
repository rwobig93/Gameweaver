import { screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState } from "react";
import { type CatalogEntry, type CatalogStatus, catalogApi } from "@/features/games/catalogApi";
import { axeViolations } from "@/test/axe";
import { renderWithApp } from "@/test/renderApp";
import { fakeSession } from "@/test/session";
import { jobsApi } from "../jobs/api";
import type { SettingEntry } from "./api";
import { GameCatalogSection } from "./GameCatalogSection";

const ADMIN = fakeSession({ admin: true });

function status(overrides: Partial<CatalogStatus> = {}): CatalogStatus {
	return {
		status: "current",
		message: "",
		last_run_at: "2026-01-02T00:00:00Z",
		last_success_at: "2026-01-02T00:00:00Z",
		failures: 0,
		built_in: false,
		used_site: "github",
		sequence: 3,
		created_at: "2026-01-01T00:00:00Z",
		commit: "0123456789abcdef",
		key_id: "K",
		games: 12,
		skipped: [],
		sites: [],
		...overrides,
	};
}

function setting(key: string, value: unknown): SettingEntry {
	return { key, value, default: value, read_only: false } as unknown as SettingEntry;
}

function Harness({ source, onChange }: { source: string; onChange: (key: string, value: unknown) => void }) {
	const [draft, setDraft] = useState<Record<string, unknown>>({});
	const entries = [
		setting("catalog.source", source),
		setting("catalog.auto_add", true),
		setting("catalog.details_source", "steam"),
		setting("catalog.custom_url", "https://example.test/games"),
		setting("catalog.custom_minisign_pubkey", ""),
		setting("catalog.custom_unsigned_url", ""),
	];
	return (
		<GameCatalogSection
			entries={entries}
			draft={draft}
			field={(entry) => <p key={entry.key}>field {entry.key}</p>}
			onChange={(key, value) => {
				setDraft((current) => ({ ...current, [key]: value }));
				onChange(key, value);
			}}
		/>
	);
}

describe("GameCatalogSection", () => {
	beforeEach(() => void vi.spyOn(catalogApi, "entries").mockResolvedValue([]));
	afterEach(() => vi.restoreAllMocks());

	it("shows the state of the catalog, hides the custom fields and starts a sync", async () => {
		vi.spyOn(catalogApi, "status").mockResolvedValue(status());
		const run = vi.spyOn(jobsApi, "run").mockResolvedValue("r9");
		await renderWithApp(<Harness source="github" onChange={() => undefined} />, "/", ADMIN);
		expect(await screen.findByText("Up to date")).toBeInTheDocument();
		expect(screen.getByText("GitHub")).toBeInTheDocument();
		expect(screen.getByText("0123456789ab")).toBeInTheDocument();
		expect(screen.queryByText("field catalog.custom_url")).not.toBeInTheDocument();
		expect(screen.getByText("field catalog.auto_add")).toBeInTheDocument();
		expect(screen.getByText("field catalog.details_source")).toBeInTheDocument();
		expect(await axeViolations()).toEqual([]);
		await userEvent.click(screen.getByRole("button", { name: "Sync now" }));
		expect(run).toHaveBeenCalledWith("catalog.sync");
	});

	it("offers to add the missing games", async () => {
		vi.spyOn(catalogApi, "status").mockResolvedValue(status());
		vi.mocked(catalogApi.entries).mockResolvedValue([
			{ id: "a", added: false },
			{ id: "b", added: true },
		] as CatalogEntry[]);
		const addAll = vi.spyOn(catalogApi, "addAll").mockResolvedValue("r7");
		await renderWithApp(<Harness source="off" onChange={() => undefined} />, "/", ADMIN);
		await userEvent.click(await screen.findByRole("button", { name: "Add all (1)" }));
		await userEvent.click(screen.getByRole("button", { name: "Add 1 game" }));
		expect(addAll).toHaveBeenCalledWith(false);
	});

	it("treats a catalog that was never published as normal and offers no sync without the permission to run jobs", async () => {
		vi.spyOn(catalogApi, "status").mockResolvedValue(
			status({
				status: "not_published",
				built_in: true,
				used_site: null,
				sites: [{ site: "github", checked_at: null, sequence: 0, created_at: null, error: "404 not found" }],
			}),
		);
		await renderWithApp(<Harness source="github" onChange={() => undefined} />, "/", fakeSession({ verbs: ["settings.manage"] }));
		expect(await screen.findByText("Nothing published yet")).toBeInTheDocument();
		expect(screen.getByText("Built into this Gameweaver")).toBeInTheDocument();
		expect(screen.queryByText(/404/)).not.toBeInTheDocument();
		expect(screen.queryByRole("alert")).not.toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Sync now" })).not.toBeInTheDocument();
	});

	it("shows why a check failed and which games are skipped", async () => {
		vi.spyOn(catalogApi, "status").mockResolvedValue(
			status({
				status: "failed",
				message: "the signature does not match",
				sites: [{ site: "gitlab", checked_at: null, sequence: 0, created_at: null, error: "timed out" }],
				skipped: [{ entry: "valheim", reason: "needs a newer Woven" }],
			}),
		);
		await renderWithApp(<Harness source="github" onChange={() => undefined} />, "/", ADMIN);
		expect(await screen.findByText("the signature does not match")).toBeInTheDocument();
		expect(screen.getByRole("list", { name: "Source errors" })).toHaveTextContent("GitLab: timed out");
		expect(screen.getByRole("list", { name: "Skipped games" })).toHaveTextContent("valheim: needs a newer Woven");
	});

	it("confirms an unsigned custom source by repeating its address", async () => {
		vi.spyOn(catalogApi, "status").mockResolvedValue(status({ status: "confirmation_needed" }));
		const change = vi.fn();
		await renderWithApp(<Harness source="custom" onChange={change} />, "/", ADMIN);
		expect(screen.getByText("field catalog.custom_url")).toBeInTheDocument();
		await userEvent.click(screen.getByRole("button", { name: "Use without a signature" }));
		expect(change).not.toHaveBeenCalled();
		await userEvent.click(screen.getByRole("button", { name: "Confirm" }));
		expect(change).toHaveBeenCalledWith("catalog.custom_unsigned_url", "https://example.test/games");
		await userEvent.click(screen.getByRole("button", { name: "Withdraw confirmation" }));
		expect(change).toHaveBeenLastCalledWith("catalog.custom_unsigned_url", "");
	});
});
