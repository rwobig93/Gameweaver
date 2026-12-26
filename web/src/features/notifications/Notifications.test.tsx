import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import type { ReactNode } from "react";
import { Toaster } from "@/components/ui";
import type { EventPayload } from "@/lib/protocol/gen/browser/EventPayload";
import { axeViolations } from "@/test/axe";
import { type Channel, type NotificationItem, type NotificationPreferences, notificationsApi } from "./api";
import { ChannelsPage } from "./ChannelsPage";
import { JobToasts, kindLabel } from "./JobToasts";
import { COUNT_CAP, countLabel, NotificationBell } from "./NotificationBell";
import { NotificationCenter } from "./NotificationCenter";
import { NotificationPreferences as PreferencesForm } from "./Preferences";

const topics = new Map<string, (payload: EventPayload, seq: number) => void>();
const navigate = vi.fn();

vi.mock("@/lib/ws/useTopic", () => ({
	useTopic: (topic: string | null, onEvent: (payload: EventPayload, seq: number) => void) => {
		if (topic) {
			topics.set(topic, onEvent);
		}
		return { kind: "live", lastSeenAt: 1 };
	},
}));

vi.mock("@tanstack/react-router", () => ({
	Link: ({ to, children, ...rest }: { to: string; children: ReactNode }) => (
		<a href={to} {...rest}>
			{children}
		</a>
	),
	useNavigate: () => navigate,
}));

// The first render of a component pays a cold start that exceeds the 1 s default on a loaded runner
const SETTLE = { timeout: 10_000 };

function note(over: Partial<NotificationItem>): NotificationItem {
	return {
		id: "n1",
		level: "info",
		title: "Hello",
		body: "",
		link: null,
		created_at: "2026-12-19T10:00:00.000Z",
		read_at: null,
		...over,
	} as NotificationItem;
}

function wrap(children: ReactNode) {
	const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
	return (
		<QueryClientProvider client={client}>
			<Toaster>{children}</Toaster>
		</QueryClientProvider>
	);
}

afterEach(() => {
	topics.clear();
	vi.restoreAllMocks();
});

describe("NotificationBell", () => {
	it("caps the visible count", () => {
		expect(countLabel(3)).toBe("3");
		expect(countLabel(COUNT_CAP + 1)).toBe(`${COUNT_CAP}+`);
	});

	it("shows the unread count and raises it when a notification arrives", async () => {
		const unread = vi.spyOn(notificationsApi, "list").mockResolvedValueOnce({ items: [], next_before: null, unread: 2 });
		render(wrap(<NotificationBell userId="u1" />));
		expect(await screen.findByRole("button", { name: "Notifications, 2 unread" }, SETTLE)).toBeInTheDocument();
		expect(screen.getByTestId("notification-count")).toHaveTextContent("2");

		unread.mockResolvedValue({ items: [], next_before: null, unread: 3 });
		act(() => topics.get("notifications:u1")?.({ type: "notification", notification: note({ title: "Backup failed", level: "error" }) as never }, 1));
		await waitFor(() => expect(screen.getByTestId("notification-count")).toHaveTextContent("3"), SETTLE);
		expect(await screen.findByText("Backup failed", undefined, SETTLE)).toBeInTheDocument();
	});
});

describe("JobToasts", () => {
	it("labels command kinds", () => {
		expect(kindLabel("server_install")).toBe("Server install");
	});

	it("toasts a failure with its message", async () => {
		render(wrap(<JobToasts />));
		act(() => topics.get("jobs")?.({ type: "activity", activity: { id: "a", kind: "backup_create", state: "failed", message: "disk full" } as never }, 1));
		expect(await screen.findByText("Backup create failed", undefined, SETTLE)).toBeInTheDocument();
		expect(screen.getByText("disk full")).toBeInTheDocument();
	});

	it("stays quiet about lookups", async () => {
		render(wrap(<JobToasts />));
		const finish = (kind: string) =>
			act(() => topics.get("jobs")?.({ type: "activity", activity: { id: kind, kind, state: "succeeded", message: null } as never }, 1));
		finish("file_list");
		finish("server_install");
		expect(await screen.findByText("Server install finished", undefined, SETTLE)).toBeInTheDocument();
		expect(screen.queryByText("File list finished")).not.toBeInTheDocument();
	});
});

describe("NotificationCenter", () => {
	it("lists notifications, marks one read and filters by level", async () => {
		const user = userEvent.setup();
		vi.spyOn(notificationsApi, "list").mockResolvedValue({
			items: [
				note({ id: "a", title: "Disk almost full", level: "warning", link: "/servers/s1" }),
				note({ id: "b", title: "Update done", level: "success", read_at: "2026-12-19T11:00:00.000Z" }),
			],
			next_before: null,
			unread: 1,
		});
		const markRead = vi.spyOn(notificationsApi, "markRead").mockResolvedValue();
		const { container } = render(wrap(<NotificationCenter />));
		expect(await screen.findByText("Disk almost full", undefined, SETTLE)).toBeInTheDocument();
		expect(screen.getByRole("link", { name: "Open" })).toHaveAttribute("href", "/servers/s1");
		expect(await axeViolations(container)).toEqual([]);

		await user.click(screen.getByRole("button", { name: "Mark read" }));
		expect(markRead).toHaveBeenCalledWith("a");
	});

	it("explains an empty list", async () => {
		vi.spyOn(notificationsApi, "list").mockResolvedValue({ items: [], next_before: null, unread: 0 });
		render(wrap(<NotificationCenter />));
		expect(await screen.findByText("No notifications", undefined, SETTLE)).toBeInTheDocument();
	});
});

describe("NotificationPreferences", () => {
	const prefs = (over: Partial<NotificationPreferences> = {}): NotificationPreferences => ({
		events: [
			{ id: "backup_failed", label: "Backup failed", email: true },
			{ id: "host_offline", label: "Host offline", email: false },
		],
		address_verified: true,
		email_ready: true,
		...over,
	});

	it("saves the chosen email events and warns when email cannot be sent", async () => {
		const user = userEvent.setup();
		vi.spyOn(notificationsApi, "preferences").mockResolvedValue(prefs({ email_ready: false, address_verified: false }));
		const save = vi.spyOn(notificationsApi, "saveEmailEvents").mockResolvedValue(prefs());
		render(wrap(<PreferencesForm />));
		expect(await screen.findByText(/not verified/, undefined, SETTLE)).toBeInTheDocument();
		expect(screen.getByText(/cannot send email yet/)).toBeInTheDocument();
		await user.click(screen.getByRole("switch", { name: "Host offline by email" }));
		expect(save).toHaveBeenCalledWith(["backup_failed", "host_offline"]);
	});
});

describe("ChannelsPage", () => {
	const channel = (over: Partial<Channel> = {}): Channel =>
		({
			id: "c1",
			kind: "webhook",
			name: "Ops hook",
			host: "hooks.example.com",
			events: ["backup_failed"],
			enabled: true,
			created_at: "2026-12-19T10:00:00.000Z",
			status: {
				last_status: "failed",
				last_error: "the destination answered HTTP 503",
				last_attempt_at: null,
				last_success_at: null,
				queued: 1,
				failed: 2,
			},
			...over,
		}) as Channel;

	it("shows the status of a channel without its URL and sends a test message", async () => {
		const user = userEvent.setup();
		vi.spyOn(notificationsApi, "channels").mockResolvedValue([channel()]);
		vi.spyOn(notificationsApi, "preferences").mockResolvedValue({
			events: [{ id: "backup_failed", label: "Backup failed", email: false }],
			address_verified: true,
			email_ready: true,
		});
		const test = vi.spyOn(notificationsApi, "testChannel").mockResolvedValue({ ok: true, message: "the destination accepted the test message" });
		render(wrap(<ChannelsPage />));
		expect(await screen.findByText("Ops hook", undefined, SETTLE)).toBeInTheDocument();
		expect(screen.getByText(/Sends to hooks.example.com: Backup failed/)).toBeInTheDocument();
		expect(screen.getByText(/the destination answered HTTP 503/)).toBeInTheDocument();
		await user.click(screen.getByRole("button", { name: "Send test message" }));
		expect(test).toHaveBeenCalledWith("c1");
		expect(await screen.findByText("the destination accepted the test message", undefined, SETTLE)).toBeInTheDocument();
	});

	it("keeps Create disabled until a webhook has a signing secret and an event", async () => {
		const user = userEvent.setup();
		vi.spyOn(notificationsApi, "channels").mockResolvedValue([]);
		vi.spyOn(notificationsApi, "preferences").mockResolvedValue({
			events: [{ id: "host_offline", label: "Host offline", email: false }],
			address_verified: true,
			email_ready: true,
		});
		const create = vi.spyOn(notificationsApi, "createChannel").mockResolvedValue(channel());
		render(wrap(<ChannelsPage />));
		await user.click(await screen.findByRole("button", { name: "Add channel" }, SETTLE));
		await user.type(screen.getByLabelText("Name"), "Alerts");
		await user.type(screen.getByLabelText(/URL/), "https://discord.com/api/webhooks/1/x");
		await user.click(screen.getByRole("switch", { name: "Host offline" }));
		expect(screen.getByRole("button", { name: "Create channel" })).toBeDisabled();
		expect(create).not.toHaveBeenCalled();
	});

	it("lists and manages the account's own channels through the personal routes", async () => {
		const user = userEvent.setup();
		const admin = vi.spyOn(notificationsApi, "channels").mockResolvedValue([]);
		vi.spyOn(notificationsApi, "ownChannels").mockResolvedValue([channel({ owner_id: "u1" })]);
		vi.spyOn(notificationsApi, "preferences").mockResolvedValue({
			events: [
				{ id: "update_available", label: "Update available", email: false },
				{ id: "backup_failed", label: "Backup failed", email: false },
			],
			address_verified: true,
			email_ready: true,
		});
		const test = vi.spyOn(notificationsApi, "testOwnChannel").mockResolvedValue({ ok: true, message: "the destination accepted the test message" });
		render(wrap(<ChannelsPage scope="own" />));
		expect(await screen.findByText("Ops hook", undefined, SETTLE)).toBeInTheDocument();
		await user.click(screen.getByRole("button", { name: "Send test message" }));
		expect(test).toHaveBeenCalledWith("c1");
		expect(admin).not.toHaveBeenCalled();
		await user.click(screen.getByRole("button", { name: "Add channel" }));
		expect(screen.getByRole("switch", { name: "Backup failed" })).toBeInTheDocument();
		expect(screen.queryByRole("switch", { name: "Update available" })).not.toBeInTheDocument();
	});

	it("lets an administrator only disable or delete a personal channel", async () => {
		vi.spyOn(notificationsApi, "channels").mockResolvedValue([channel({ owner_id: "u1" })]);
		vi.spyOn(notificationsApi, "preferences").mockResolvedValue({
			events: [{ id: "backup_failed", label: "Backup failed", email: false }],
			address_verified: true,
			email_ready: true,
		});
		render(wrap(<ChannelsPage />));
		expect(await screen.findByText("Personal", undefined, SETTLE)).toBeInTheDocument();
		expect(screen.queryByRole("button", { name: "Send test message" })).not.toBeInTheDocument();
		expect(screen.getByRole("button", { name: "Delete" })).toBeInTheDocument();
	});
});
