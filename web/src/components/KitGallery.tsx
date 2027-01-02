import { useState } from "react";
import { MdAdd, MdDns, MdGridView, MdPlayArrow, MdRefresh, MdStar, MdStop, MdTableRows } from "react-icons/md";
import {
	CardGrid,
	type DataColumn,
	DataTable,
	EntityCard,
	KeyValueList,
	ListToolbar,
	Pagination,
	type SimpleColumn,
	SimpleTable,
	StatTile,
} from "@/components/data";
import { CollapsibleSection, FilterItem, PageFilterBar, PageFilterScope, usePageFilter, useSectionState } from "@/components/filter";
import { ActionBar, FloatingToolbar, OverflowMenu, PageHeader, PageLayout, RowList, RowListItem, Section, SectionNav, Stack } from "@/components/layout";
import { StatusBadge } from "@/components/status";
import {
	Alert,
	Badge,
	Button,
	type ButtonIntent,
	Card,
	Checkbox,
	CheckboxGroup,
	CodeBlock,
	Combobox,
	ConfirmDestructive,
	CopyButton,
	Dialog,
	DialogClose,
	EmptyState,
	ErrorState,
	FileInput,
	FormRow,
	GameArt,
	IconButton,
	PasswordField,
	ProgressBar,
	RadioGroup,
	SegmentedControl,
	Select,
	Skeleton,
	Spinner,
	Switch,
	Tabs,
	Text,
	TextArea,
	TextField,
	Tooltip,
} from "@/components/ui";

const INTENTS: ButtonIntent[] = ["primary", "secondary", "tertiary", "success", "warning", "error", "info", "neutral"];
const VARIANTS = ["filled", "outlined", "text"] as const;

interface Sample {
	id: string;
	name: string;
	game: string;
	players: number;
}

const ROWS: Sample[] = [
	{ id: "1", name: "Survival", game: "Minecraft", players: 12 },
	{ id: "2", name: "Creative", game: "Minecraft", players: 3 },
	{ id: "3", name: "Longship", game: "Valheim", players: 0 },
];

const COLUMNS: SimpleColumn<Sample>[] & DataColumn<Sample>[] = [
	{ id: "name", header: "Name", primary: true, cell: (row) => row.name },
	{ id: "game", header: "Game", cell: (row) => row.game },
	{ id: "players", header: "Players", align: "end", cell: (row) => row.players },
];

const ACTION_COLUMNS: SimpleColumn<Sample>[] = [
	...COLUMNS,
	{
		id: "actions",
		header: "Actions",
		hideHeader: true,
		align: "end",
		cell: (row) => (
			<Button intent="neutral" variant="text" aria-label={`Edit ${row.name}`}>
				Edit
			</Button>
		),
	},
];

/** Development-only sample of every shared component; the style preview page renders it. */
/** The page filter with sections that open and close. */
function FilterSample() {
	const filter = usePageFilter();
	const sections = useSectionState("style");
	return (
		<PageFilterScope filter={filter} sections={sections}>
			<PageFilterBar filter={filter} sections={sections} />
			<CollapsibleSection id="sample-retention" title="Data retention">
				<FilterItem terms={["Days to keep history", "history.days", 30]}>
					<TextField label="Days to keep history" defaultValue="30" />
				</FilterItem>
			</CollapsibleSection>
			<CollapsibleSection id="sample-about" title="About this install" searchContent>
				<Text>Installed from a tarball.</Text>
			</CollapsibleSection>
		</PageFilterScope>
	);
}

export function KitGallery() {
	const [view, setView] = useState<"grid" | "table">("grid");
	const [text, setText] = useState("");
	const [filter, setFilter] = useState<string | undefined>("running");
	const [checked, setChecked] = useState<string[]>(["start"]);
	const [host, setHost] = useState("alpha");
	const [game, setGame] = useState<string | null>("mc");
	const [password, setPassword] = useState("");
	const [floating, setFloating] = useState(false);
	// Radix Select and Tabs set style attributes, which the style preview otherwise has none of, so they mount on request
	const [radix, setRadix] = useState(false);

	return (
		<PageLayout>
			<PageHeader
				title="Survival"
				meta={<StatusBadge state="ready" />}
				description="Page header: title, status, description and actions."
				actions={
					<>
						<Button intent="neutral" startIcon={<MdRefresh aria-hidden="true" />}>
							Restart
						</Button>
						<Button variant="filled" startIcon={<MdPlayArrow aria-hidden="true" />}>
							Start server
						</Button>
						<OverflowMenu label="More actions" items={[{ id: "favorite", label: "Favorite", icon: <MdStar />, onSelect: () => undefined }]} />
					</>
				}
			/>
			<SectionNav
				label="Sample sections"
				items={[
					{ to: "/__style", label: "Style preview", exact: true },
					{ to: "/account", label: "Account" },
					{ to: "/account/security", label: "Security" },
				]}
			/>

			<Section title="Summary" tone="primary">
				<CardGrid size="tile" aria-label="Summary figures">
					<StatTile label="Running servers" value={4} detail="of 6" tone="success" />
					<StatTile label="Stopped servers" value={2} detail="of 6" />
					<StatTile label="Crashed servers" value={1} detail="needs attention" tone="error" />
					<StatTile label="Activities" value={3} detail="queued or in progress" tone="info" />
				</CardGrid>
			</Section>

			<CardGrid aria-label="Sample cards">
				<EntityCard
					title={<a href="/__style">Survival</a>}
					subtitle="Minecraft"
					status={<StatusBadge state="ready" />}
					media={<GameArt kind="header" src={null} />}
					alertState="running"
					actions={
						<>
							<Button intent="neutral" startIcon={<MdStop aria-hidden="true" />}>
								Stop
							</Button>
							<Button intent="neutral" startIcon={<MdRefresh aria-hidden="true" />}>
								Restart
							</Button>
						</>
					}
				/>
				<EntityCard title="Alpha" subtitle="linux x86_64" status={<StatusBadge state="online" />}>
					<span>CPU 42%</span>
					<ProgressBar label="CPU of Alpha" value={42} />
					<span>Memory 11 of 32 GiB</span>
					<ProgressBar label="Memory of Alpha" value={34} />
				</EntityCard>
				<EntityCard
					title="Bravo"
					subtitle="windows x86_64"
					status={<StatusBadge state="offline" />}
					alertState="error"
					selected
					actions={<Button intent="neutral">Diagnose</Button>}
				>
					<Text tone="error" size="sm">
						Went offline 12 minutes ago
					</Text>
				</EntityCard>
			</CardGrid>

			<Section
				title="Simple table"
				flush
				actions={
					<Button intent="neutral" startIcon={<MdAdd aria-hidden="true" />}>
						Add
					</Button>
				}
			>
				<SimpleTable caption="Servers" columns={ACTION_COLUMNS} rows={ROWS} rowKey={(row) => row.id} />
			</Section>

			<ListToolbar
				searchLabel="Search servers"
				text={text}
				onTextChange={setText}
				filters={[
					{
						key: "state",
						label: "State",
						value: filter,
						options: [
							{ value: "running", label: "Running" },
							{ value: "stopped", label: "Stopped" },
						],
					},
				]}
				onFilterChange={(_, value) => setFilter(value)}
				end={
					<SegmentedControl
						label="View"
						value={view}
						onChange={setView}
						options={[
							{ value: "grid", label: "Grid", icon: <MdGridView /> },
							{ value: "table", label: "Table", icon: <MdTableRows /> },
						]}
					/>
				}
			/>
			<DataTable label="All servers" columns={COLUMNS} rows={ROWS} rowKey={(row) => row.id} empty={null} viewKey="sample" />
			<Pagination page={1} perPage={25} total={3} onPageChange={() => undefined} />

			<Section title="Details">
				<KeyValueList
					items={[
						{ label: "Game", value: "Minecraft" },
						{ label: "Installed version", value: "1.21.4" },
						{ label: "Visibility", value: "Private, only people with a grant see it" },
						{ label: "State", value: <Badge tone="success">Running</Badge> },
					]}
				/>
				<CodeBlock label="install command" code="curl -fsSL https://example.test/install.sh | sh -s -- --server https://gameweaver.example.test" />
			</Section>

			<Section title="Rows">
				<RowList aria-label="Issues">
					<RowListItem status={<StatusBadge state="offline" />} actions={<Button intent="neutral">View</Button>}>
						Basement host
					</RowListItem>
					<RowListItem status={<StatusBadge state="error" />} actions={<Button intent="neutral">View</Button>}>
						Survival
					</RowListItem>
				</RowList>
			</Section>

			<Section title="Buttons">
				{VARIANTS.map((variant) => (
					<Stack key={variant} direction="row" gap="sm">
						{INTENTS.map((intent) => (
							<Button key={intent} variant={variant} intent={intent}>
								{`${intent[0]?.toUpperCase()}${intent.slice(1)} ${variant}`}
							</Button>
						))}
					</Stack>
				))}
				<Stack direction="row" gap="sm">
					<Button disabled>Disabled</Button>
					<Button variant="filled" pending>
						Saving
					</Button>
					<Button asChild intent="neutral">
						<a href="/__style">Link as button</a>
					</Button>
					<IconButton label="Refresh">
						<MdRefresh />
					</IconButton>
					<CopyButton text="sample" />
					<Tooltip content="A short explanation">
						<Button intent="neutral" variant="text">
							With tooltip
						</Button>
					</Tooltip>
					<Dialog
						title="Rename server"
						trigger={<Button intent="neutral">Open dialog</Button>}
						footer={
							<DialogClose asChild>
								<Button intent="neutral">Cancel</Button>
							</DialogClose>
						}
					>
						<TextField label="Server name" defaultValue="Survival" />
					</Dialog>
					<ConfirmDestructive
						targetName="Survival"
						verb="Delete"
						consequences="The server and its backups are removed."
						onConfirm={() => undefined}
						trigger={<Button intent="error">Delete</Button>}
					/>
					<Button intent="neutral" aria-pressed={floating} onClick={() => setFloating((current) => !current)}>
						Floating toolbar
					</Button>
				</Stack>
				{floating ? (
					<FloatingToolbar label="Edit actions">
						<Button variant="filled">Save</Button>
						<Button intent="neutral">Discard</Button>
					</FloatingToolbar>
				) : null}
			</Section>

			<Section title="Messages">
				<Alert tone="info" title="A new version is available" action={<Button intent="neutral">Reload</Button>}>
					Reload when your changes are saved.
				</Alert>
				<Alert tone="success">The backup finished.</Alert>
				<Alert tone="warning" title="Email is not set up" onDismiss={() => undefined}>
					Invitations and password reset are off.
				</Alert>
				<Alert tone="error">The host could not be reached.</Alert>
				<Stack direction="row" gap="sm">
					<Badge>Neutral</Badge>
					<Badge tone="primary">Primary</Badge>
					<Badge tone="info">Info</Badge>
					<Badge tone="success">Success</Badge>
					<Badge tone="warning">Warning</Badge>
					<Badge tone="error">Error</Badge>
					<StatusBadge state="starting" />
					<StatusBadge state="crashed" />
					<Spinner label="Loading" />
				</Stack>
				<Text tone="muted">Muted text for hints and secondary facts.</Text>
				<Skeleton />
			</Section>

			<Section
				title="Forms"
				footer={
					<>
						<Button intent="neutral">Discard changes</Button>
						<Button variant="filled">Save</Button>
					</>
				}
			>
				<FormRow actions={<Button intent="neutral">Add port range</Button>}>
					<TextField label="First port" type="number" defaultValue={27000} />
					<TextField label="Last port" type="number" defaultValue={27100} hint="Inclusive" />
					<TextField label="Protocol" defaultValue="udp" />
				</FormRow>
				<TextField label="Name" defaultValue="Survival" error="This name is taken" />
				<PasswordField label="Join password" value={password} onValueChange={setPassword} allowGenerate />
				<Combobox
					label="Game"
					value={game}
					onValueChange={setGame}
					options={[
						{ value: "mc", label: "Minecraft" },
						{ value: "val", label: "Valheim" },
					]}
				/>
				<TextArea label="Launch arguments" mono defaultValue={"-nographics\n-port 27015"} />
				<FileInput label="Theme file" accept=".json" />
				<Switch label="Start with the host" defaultChecked />
				<Checkbox label="I understand the database is not restored" hint="Take a backup first." />
				<Checkbox label="Disabled choice" disabled />
				<CheckboxGroup
					label="Permissions"
					columns
					value={checked}
					onChange={setChecked}
					options={[
						{ value: "start", label: "server.start", hint: "Start a server" },
						{ value: "stop", label: "server.stop", hint: "Stop a server" },
						{ value: "delete", label: "server.delete", hint: "Delete a server", disabled: true },
					]}
				/>
				<RadioGroup
					label="Host"
					variant="cards"
					value={host}
					onChange={setHost}
					options={[
						{ value: "alpha", label: "Alpha", meta: <Badge tone="success">online</Badge>, hint: "Costs 10 credits" },
						{ value: "bravo", label: "Bravo", meta: <Badge>offline</Badge>, hint: "The host is offline", disabled: true },
					]}
				/>
			</Section>

			<ActionBar status="Unsaved changes">
				<Button variant="filled">Save</Button>
				<Button intent="neutral">Discard changes</Button>
			</ActionBar>

			<Button intent="neutral" aria-pressed={radix} onClick={() => setRadix((current) => !current)}>
				Tabs and select
			</Button>
			{radix ? (
				<>
					<Card>
						<Select
							label="Level"
							showLabel
							defaultValue="all"
							options={[
								{ value: "all", label: "All levels" },
								{ value: "error", label: "Errors" },
							]}
						/>
					</Card>
					<Tabs
						label="Sample tabs"
						tabs={[
							{
								value: "overview",
								label: "Overview",
								content: (
									<Section title="Empty list">
										<EmptyState
											level={3}
											title="No backups yet"
											description="Take a backup now or set a schedule."
											icon={<MdDns />}
											action={<Button variant="filled">Back up now</Button>}
										/>
									</Section>
								),
							},
							{ value: "activity", label: "Activity", content: <Text>Nothing has happened yet.</Text> },
						]}
					/>
				</>
			) : null}
			<Card>
				<Text>A card is a surface without a title.</Text>
			</Card>
			<EmptyState
				title="No hosts yet"
				description="A host runs your game servers."
				icon={<MdDns />}
				action={<Button variant="filled">Add your first host</Button>}
			/>
			<ErrorState message="The list could not be loaded" requestId="req-sample" onRetry={() => undefined} />
			<FilterSample />
		</PageLayout>
	);
}
