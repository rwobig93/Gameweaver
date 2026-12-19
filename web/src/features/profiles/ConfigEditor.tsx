import { Fragment, useId, useState } from "react";
import { Badge, type BadgeTone, Button, EmptyState, TextField } from "@/components/ui";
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
}

const PROVENANCE: Record<Layer, { label: string; tone: BadgeTone }> = {
	game_default: { label: "Default", tone: "neutral" },
	shared_profile: { label: "Shared", tone: "info" },
	server_override: { label: "Override", tone: "warning" },
};

/** Settings grouped by resource and category, with friendly names, provenance badges and a search box. */
export function ConfigEditor({ rows, onChange, onReset, errors, readOnly = false }: ConfigEditorProps) {
	const [term, setTerm] = useState("");
	const headingId = useId();
	const needle = term.trim().toLowerCase();
	const visible = needle
		? rows.filter((row) => [row.label, row.key, row.category, row.value, row.resourceKey].some((text) => text.toLowerCase().includes(needle)))
		: rows;

	const resources = [...new Set(visible.map((row) => row.resourceKey))];

	return (
		<div>
			<TextField
				label="Search settings"
				type="search"
				value={term}
				onChange={(event) => setTerm(event.target.value)}
				autoComplete="off"
				maxLength={200}
			/>
			<p role="status" aria-live="polite">
				{rows.length === 0 ? "" : `${visible.length} of ${rows.length} settings shown`}
			</p>
			{rows.length === 0 ? (
				<EmptyState title="No settings" description="This game's default profile defines no structured settings yet." />
			) : visible.length === 0 ? (
				<EmptyState title="No matching settings" description="Change the search to see more." />
			) : (
				<div className={classes.groups}>
					{resources.map((resourceKey) => {
						const inResource = visible.filter((row) => row.resourceKey === resourceKey);
						const categories = [...new Set(inResource.map((row) => row.category))];
						const path = inResource[0]?.resourcePath;
						return (
							<section key={resourceKey} className={classes.resource} aria-labelledby={`${headingId}-${resourceKey}`}>
								<h3 id={`${headingId}-${resourceKey}`} className={classes.resourceTitle}>
									{resourceKey} {path ? <span className={classes.path}>{path}</span> : null}
								</h3>
								{categories.map((category) => (
									<Fragment key={category}>
										{category ? <h4 className={classes.categoryTitle}>{category}</h4> : null}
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
																autoComplete="off"
																spellCheck={false}
																onChange={(event) => onChange(row, event.target.value)}
															/>
															<span className={classes.meta}>
																<Badge tone={badge.tone}>{badge.label}</Badge>
																{onReset && row.resettable && !readOnly ? (
																	<Button
																		intent="secondary"
																		aria-label={`Reset ${row.label} to the inherited value`}
																		onClick={() => onReset(row)}
																	>
																		Reset
																	</Button>
																) : null}
															</span>
														</li>
													);
												})}
										</ul>
									</Fragment>
								))}
							</section>
						);
					})}
				</div>
			)}
		</div>
	);
}
