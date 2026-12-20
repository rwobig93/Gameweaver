import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type NotificationItem = components["schemas"]["NotificationView"];
export type NotificationPage = components["schemas"]["NotificationList"];
export type NotificationLevel = NotificationItem["level"];
export type NotificationPreferences = components["schemas"]["NotificationPreferencesView"];
export type Channel = components["schemas"]["NotificationChannelView"];
export type ChannelKind = Channel["kind"];
export type NewChannel = components["schemas"]["NewNotificationChannel"];
export type ChannelPatch = components["schemas"]["NotificationChannelPatch"];
export type ChannelTestResult = components["schemas"]["ChannelTestResult"];

export const PAGE_SIZE = 25;

/** Calls behind the notification centre, the preferences and the channel administration. */
export class NotificationsApi {
	// #region Notifications
	public async list(options: { unread: boolean; limit: number; before?: string }): Promise<NotificationPage> {
		const query = { unread: options.unread, limit: options.limit, ...(options.before ? { before: options.before } : {}) };
		return unwrap(await api.GET("/api/v1/notifications", { params: { query } }));
	}

	public async markRead(id: string): Promise<void> {
		unwrap(await api.POST("/api/v1/notifications/{id}/read", { params: { path: { id } } }));
	}

	public async markAllRead(): Promise<void> {
		unwrap(await api.POST("/api/v1/notifications/read-all"));
	}
	// #endregion

	// #region Preferences
	public async preferences(): Promise<NotificationPreferences> {
		return unwrap(await api.GET("/api/v1/me/notification-preferences"));
	}

	/** Replaces the event types also sent by email. */
	public async saveEmailEvents(email: string[]): Promise<NotificationPreferences> {
		return unwrap(await api.PUT("/api/v1/me/notification-preferences", { body: { email } }));
	}
	// #endregion

	// #region Channels
	public async channels(): Promise<Channel[]> {
		return unwrap(await api.GET("/api/v1/admin/notification-channels"));
	}

	public async createChannel(body: NewChannel): Promise<Channel> {
		return unwrap(await api.POST("/api/v1/admin/notification-channels", { body }));
	}

	public async updateChannel(id: string, body: ChannelPatch): Promise<Channel> {
		return unwrap(await api.PATCH("/api/v1/admin/notification-channels/{id}", { params: { path: { id } }, body }));
	}

	public async deleteChannel(id: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/admin/notification-channels/{id}", { params: { path: { id } } }));
	}

	public async testChannel(id: string): Promise<ChannelTestResult> {
		return unwrap(await api.POST("/api/v1/admin/notification-channels/{id}/test", { params: { path: { id } } }));
	}
	// #endregion

	// #region Personal channels
	public async ownChannels(): Promise<Channel[]> {
		return unwrap(await api.GET("/api/v1/me/notification-channels"));
	}

	public async createOwnChannel(body: NewChannel): Promise<Channel> {
		return unwrap(await api.POST("/api/v1/me/notification-channels", { body }));
	}

	public async updateOwnChannel(id: string, body: ChannelPatch): Promise<Channel> {
		return unwrap(await api.PATCH("/api/v1/me/notification-channels/{id}", { params: { path: { id } }, body }));
	}

	public async deleteOwnChannel(id: string): Promise<void> {
		unwrap(await api.DELETE("/api/v1/me/notification-channels/{id}", { params: { path: { id } } }));
	}

	public async testOwnChannel(id: string): Promise<ChannelTestResult> {
		return unwrap(await api.POST("/api/v1/me/notification-channels/{id}/test", { params: { path: { id } } }));
	}
	// #endregion
}

export const notificationsApi = new NotificationsApi();
