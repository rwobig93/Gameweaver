import type { ReactNode } from "react";
import classes from "./StylePreview.module.css";
import { useTheme } from "./themeContext";
import { MOTION_PREFERENCES, THEMES, type ThemeId } from "./themes";

const SWATCH_CLASSES = [
	classes.swatchPrimary,
	classes.swatchSecondary,
	classes.swatchTertiary,
	classes.swatchInfo,
	classes.swatchSuccess,
	classes.swatchWarning,
	classes.swatchError,
];

function ThemePanel({ id, label }: { id: ThemeId; label: string }) {
	return (
		<section className={classes.panel} data-theme={id} aria-label={`${label} theme sample`}>
			<div className={classes.appbar}>{label}</div>
			<div className={classes.swatches}>
				{SWATCH_CLASSES.map((swatch) => (
					<span key={swatch} className={`${classes.swatch} ${swatch}`} />
				))}
			</div>
			<p>Primary text on the surface</p>
			<p className={classes.muted}>Secondary text on the surface</p>
		</section>
	);
}

function Section({ title, children }: { title: string; children: ReactNode }) {
	return (
		<section className={classes.section}>
			<h2>{title}</h2>
			<div className={classes.row}>{children}</div>
		</section>
	);
}

/** Development-only gallery of the background, every effect and every theme. */
export function StylePreview() {
	const { themeId, setTheme, gamerMode, setGamerMode, motion } = useTheme();

	return (
		<div className={classes.page}>
			<h1 className="rainbow-text">Style preview</h1>
			<fieldset className={classes.controls}>
				<legend className="gw-sr-only">Preview controls</legend>
				{THEMES.map((theme) => (
					<button key={theme.id} type="button" className={classes.button} aria-pressed={theme.id === themeId} onClick={() => setTheme(theme.id)}>
						{theme.label}
					</button>
				))}
				<button type="button" className={classes.button} aria-pressed={gamerMode} onClick={() => setGamerMode(!gamerMode)}>
					Gamer mode
				</button>
				{MOTION_PREFERENCES.map((preference) => (
					<button
						key={preference}
						type="button"
						className={classes.button}
						aria-pressed={motion.preference === preference}
						onClick={() => motion.setPreference(preference)}
					>
						Motion: {preference}
					</button>
				))}
			</fieldset>

			<Section title="Themes">
				<div className={classes.grid}>
					{THEMES.map((theme) => (
						<ThemePanel key={theme.id} id={theme.id} label={theme.label} />
					))}
				</div>
			</Section>

			<Section title="Alerts">
				<div className={`${classes.box} border-pulse-error`}>border-pulse-error</div>
				<div className={`${classes.box} border-pulse-warning`}>border-pulse-warning</div>
				<div className={`${classes.box} border-pulse-info`}>border-pulse-info</div>
				<div className={`${classes.box} border-glowing-error`}>border-glowing-error</div>
			</Section>

			<Section title="Status borders">
				<div className={`${classes.box} border-status-default`}>Idle (hover)</div>
				<div className={`${classes.box} border-status-success`}>Running</div>
				<div className={`${classes.box} border-status-error`}>Failing</div>
			</Section>

			<Section title="Gamer mode">
				<div className={`${classes.box} border-rainbow`}>border-rainbow</div>
				<div className={`${classes.box} border-rainbow-glow`}>border-rainbow-glow (hover)</div>
				<div className={`${classes.box} border-rainbow-glow`} data-running="">
					border-rainbow-glow (running)
				</div>
				<span className="rainbow-text">rainbow-text</span>
			</Section>

			<Section title="Cards">
				<div className={`${classes.card} game-card-lift`}>
					<img className={classes.cardImage} src="/images/game-default-vertical.jpg" alt="" />
				</div>
				<div className={`${classes.card} game-card-slide`}>
					<img className={classes.cardImage} src="/images/game-default-horizontal.jpg" alt="" />
				</div>
				<div className={`${classes.card} darken-content game-card-lift`}>
					<img className={classes.cardImage} src="/images/host-default-vertical.jpg" alt="" />
					<div className="overlay-stack">darken-content</div>
				</div>
			</Section>

			<Section title="Section headers">
				<div className={`${classes.box} section-header-primary`}>section-header-primary</div>
				<div className={`${classes.box} section-header-secondary`}>section-header-secondary</div>
				<div className={`${classes.box} section-header-tertiary`}>section-header-tertiary</div>
			</Section>
		</div>
	);
}
