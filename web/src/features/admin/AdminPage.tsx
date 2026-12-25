import type { ReactNode } from "react";
import { PageHeader, PageLayout, type PageLayoutProps } from "@/components/layout";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import { AdminNav } from "./AdminNav";

export interface AdminPageProps {
	title: string;
	/** `form` for settings and editors, `wide` for lists. */
	width?: PageLayoutProps["width"];
	/** Badges beside the title. */
	meta?: ReactNode;
	/** Page actions, the primary one last. */
	actions?: ReactNode;
	description?: ReactNode;
	children?: ReactNode;
}

/** The frame every admin page shares: header, the admin navigation and the page's blocks. */
export function AdminPage({ title, width = "wide", meta, actions, description, children }: AdminPageProps) {
	const breadcrumbs = useBreadcrumbs();
	return (
		<PageLayout width={width}>
			<PageHeader title={title} meta={meta} actions={actions} description={description} breadcrumbs={breadcrumbs} />
			<AdminNav />
			{children}
		</PageLayout>
	);
}
