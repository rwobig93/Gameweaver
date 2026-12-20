import { useEffect, useRef } from "react";
import { Badge, Button, Card, SectionHeader } from "@/components/ui";
import { CustomThemeStyle } from "@/features/theme";
import classes from "./Account.module.css";
import { type AccountTheme, ThemeFile } from "./themeFile";

/** A sample of the interface drawn with `theme`; the colours are scoped to this block and do not touch the page. */
export function ThemePreview({ theme }: { theme: AccountTheme }) {
	const ref = useRef<HTMLDivElement>(null);

	useEffect(() => {
		const element = ref.current;
		if (!element) {
			return;
		}
		const style = new CustomThemeStyle(element);
		style.apply(ThemeFile.toColors(theme));
		return () => style.clear();
	}, [theme]);

	return (
		<section ref={ref} data-theme="dark" className={classes.preview} aria-label="Theme preview">
			<SectionHeader title="Section header" level={3} />
			<div className={classes.previewActions}>
				<Button intent="primary" variant="filled">
					Primary
				</Button>
				<Button intent="secondary">Secondary</Button>
				<Button intent="tertiary">Tertiary</Button>
			</div>
			<div className={classes.previewActions}>
				<Badge tone="success">Success</Badge>
				<Badge tone="info">Info</Badge>
				<Badge tone="warning">Warning</Badge>
				<Badge tone="error">Error</Badge>
			</div>
			<div className={`${classes.alert} ${classes.alertSuccess}`}>Success alert</div>
			<div className={`${classes.alert} ${classes.alertInfo}`}>Info alert</div>
			<div className={`${classes.alert} ${classes.alertWarning}`}>Warning alert</div>
			<div className={`${classes.alert} ${classes.alertError}`}>Error alert</div>
			<Card className={classes.statusCard}>
				<p>A card with a status border holds the content of a page.</p>
			</Card>
			<p>Primary and secondary text sit on the background, the surface, the title bar and the navigation bar.</p>
		</section>
	);
}
