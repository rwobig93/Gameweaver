import { Fragment, useId, useState } from "react";
import { ListToolbar } from "@/components/data";
import { Section, Stack } from "@/components/layout";
import { Badge, type BadgeTone, Button, EmptyState, Text, TextField } from "@/components/ui";
import classes from "./ConfigEditor.module.css";
import type { ConfigRow, Layer } from "./definition";

export interface ConfigEditorProps {
	rows: ConfigRow[];
	onChange: (row: ConfigRow, value: string) => void;
	/** Drops this profile's own value so the inherited one applies; offered on rows that have one. */
	onReset?: (row: ConfigRow) => void;
	/** Server validation text by row id. */
	errors?: ReadonlyMap<string, string>;
	readOnly?: boolean;
	/** Heading level of the resource sections; 2 when nothing but the page title is above them. */
	level?: 2 | 3;
}

const PROVENANCE: Record<Layer, { label: string; tone: BadgeTone }> = {
	game_default: { label: "Default", tone: "neutral" },
	shared_profile: { label: "Shared", tone: "info" },
	server_override: { label: "Override", tone: "warning" },
};

/** Settings grouped by resource and category, with friendly names, provenance badges and a search box. */
export function ConfigEditor({ rows, onChange, onReset, errors, readOnly = false, level = 3 }: ConfigEditorProps) {
	const [term, setTerm] = useState("");
	const headingId = useId();
	const needle = term.trim().toLowerCase();
	const visible = needle
		? rows.filter((row) => [row.label, row.key, row.category, row.value, row.resourceKey].some((text) => text.toLowerCase().includes(needle)))
		: rows;

	const resources = [...new Set(visible.map((row) => row.resourceKey))];
	const CategoryHeading = level === 2 ? "h3" : "h4";

	return (
		<Stack gap="lg">
			<ListToolbar
				searchLabel="Search settings"
				text={term}
				onTextChange={setTerm}
				end={
					<Text role="status" aria-live="polite" tone="muted" size="sm">
						{rows.length === 0 ? "" : `${visible.length} of ${rows.length} settings shown`}
					</Text>
				}
			/>
			{rows.length === 0 ? (
				<EmptyState level={level} title="No settings" description="This game's default profile defines no structured settings yet." />
			) : visible.length === 0 ? (
				<EmptyState level={level} title="No matching settings" description="Change the search to see more." />
			) : (
				resources.map((resourceKey) => {
					const inResource = visible.filter((row) => row.resourceKey === resourceKey);
					const categories = [...new Set(inResource.map((row) => row.category))];
					const path = inResource[0]?.resourcePath;
					return (
						<Section key={resourceKey} title={resourceKey} level={level} id={`${headingId}-${resourceKey}`}>
							{path && path !== resourceKey ? (
								<Text tone="muted" size="sm" mono>
									{path}
								</Text>
							) : null}
							{categories.map((category) => (
								<Fragment key={category}>
									{category ? <CategoryHeading className={classes.categoryTitle}>{category}</CategoryHeading> : null}
									<ul className={classes.items} aria-label={category ? `${resourceKey}, ${category}` : resourceKey}>
										{inResource
											.filter((row) => row.category === category)
											.map((row) => {
												const badge = PROVENANCE[row.provenance];
												return (
													<li key={row.id} className={classes.item}>
														<TextField
															label={row.label}
															value={row.value}
															readOnly={readOnly}
															error={errors?.get(row.id)}
															hint={row.omittedWhenEmpty ? "Left out while its password or limit is not set" : undefined}
															autoComplete="off"
															spellCheck={false}
															onChange={(event) => onChange(row, event.target.value)}
														/>
														<span className={classes.meta}>
															<Badge tone={badge.tone}>{badge.label}</Badge>
															{onReset && row.resettable && !readOnly ? (
																<Button
																	intent="neutral"
																	aria-label={`Reset ${row.label} to the inherited value`}
																	onClick={() => onReset(row)}
																>
																	Reset to inherited
																</Button>
															) : null}
														</span>
													</li>
												);
											})}
									</ul>
								</Fragment>
							))}
						</Section>
					);
				})
			)}
		</Stack>
	);
}
