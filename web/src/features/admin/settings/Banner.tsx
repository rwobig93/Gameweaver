import { type ReactNode, useState } from "react";
import { MdClose } from "react-icons/md";
import { SafeRichText } from "@/components/safe";
import { IconButton } from "@/components/ui";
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
		<section className={classes.banner} data-level={level} aria-label={label}>
			<div className={classes.body}>{markdown !== undefined ? <SafeRichText source={markdown} profile="banner" /> : children}</div>
			{canDismiss ? (
				<IconButton
					label={`Dismiss ${label.toLowerCase()}`}
					intent="secondary"
					onClick={() => {
						remember(dismissKey, version);
						setHidden(true);
					}}
				>
					<MdClose />
				</IconButton>
			) : null}
		</section>
	);
}
