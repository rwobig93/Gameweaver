import type { ReactNode } from "react";
import { PageHeader, PageLayout, SectionNav } from "@/components/layout";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";

const LINKS = [
	{ to: "/account", label: "Profile" },
	{ to: "/account/security", label: "Security" },
	{ to: "/account/preferences", label: "Preferences" },
	{ to: "/account/notifications", label: "Notifications" },
	{ to: "/account/notification-channels", label: "My channels" },
	{ to: "/account/themes", label: "Themes" },
] as const;

/** Heading and links between the account pages. */
export function AccountPage({ title, children }: { title: string; children: ReactNode }) {
	const breadcrumbs = useBreadcrumbs();
	return (
		<PageLayout width="form">
			<PageHeader title={title} breadcrumbs={breadcrumbs} />
			<SectionNav label="Account" items={LINKS} />
			{children}
		</PageLayout>
	);
}
