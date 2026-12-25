import { type ReactNode, useState } from "react";
import { SafeRichText } from "@/components/safe";
import { Alert } from "@/components/ui";
import classes from "./Banner.module.css";
import type { BannerLevel } from "./bannerValue";

export interface BannerProps {
	/** Accessible name of the region. */
	label: string;
	level: BannerLevel;
	/** Markdown from the server; rendered only through the sanitiser's `banner` profile. */
	markdown?: string;
	/** Plain content for built-in notices; used instead of `markdown`. */
	children?: ReactNode;
	/** Identifies the banner for per-session dismissal; only info banners can be dismissed. */
	dismissKey?: string;
}

const STORAGE_PREFIX = "gw.banner.dismissed.";

function dismissed(key: string, version: string): boolean {
	try {
		return window.sessionStorage.getItem(STORAGE_PREFIX + key) === version;
	} catch {
		return false;
	}
}

function remember(key: string, version: string): void {
	try {
		window.sessionStorage.setItem(STORAGE_PREFIX + key, version);
	} catch {
		// Storage can be unavailable; the banner then returns on the next page load.
	}
}

/** A notice region above or below the page content; info banners can be dismissed for the rest of the browser session. */
export function Banner({ label, level, markdown, children, dismissKey }: BannerProps) {
	const version = markdown ?? "";
	const canDismiss = level === "info" && dismissKey !== undefined;
	const [hidden, setHidden] = useState(() => canDismiss && dismissed(dismissKey, version));
	if (hidden) {
		return null;
	}
	return (
		<section aria-label={label}>
			<Alert
				tone={level}
				role="note"
				className={classes.banner}
				{...(canDismiss
					? {
							dismissLabel: `Dismiss ${label.toLowerCase()}`,
							onDismiss: () => {
								remember(dismissKey, version);
								setHidden(true);
							},
						}
					: {})}
			>
				{markdown !== undefined ? <SafeRichText source={markdown} profile="banner" /> : children}
			</Alert>
		</section>
	);
}
