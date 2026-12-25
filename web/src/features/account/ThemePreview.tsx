import { useEffect, useRef } from "react";
import { Section, Stack } from "@/components/layout";
import { Alert, Badge, Button, Card, Text } from "@/components/ui";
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
			<Section title="Section header" level={3} tone="primary">
				<Stack direction="row" gap="sm">
					<Button intent="primary" variant="filled">
						Primary
					</Button>
					<Button intent="secondary">Secondary</Button>
					<Button intent="tertiary">Tertiary</Button>
				</Stack>
				<Stack direction="row" gap="sm">
					<Badge tone="success">Success</Badge>
					<Badge tone="info">Info</Badge>
					<Badge tone="warning">Warning</Badge>
					<Badge tone="error">Error</Badge>
				</Stack>
				<Alert tone="success" role="note">
					Success alert
				</Alert>
				<Alert tone="info" role="note">
					Info alert
				</Alert>
				<Alert tone="warning" role="note">
					Warning alert
				</Alert>
				<Alert tone="error" role="note">
					Error alert
				</Alert>
			</Section>
			<Card className={classes.statusCard}>
				<p>A card with a status border holds the content of a page.</p>
			</Card>
			<Text tone="muted">Primary and secondary text sit on the background, the surface, the title bar and the navigation bar.</Text>
		</section>
	);
}
