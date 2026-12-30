import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Stack } from "@/components/layout";
import { Alert, AlertDialog, Button, Select, Text, useToast } from "@/components/ui";
import { type DiscoveryDiff, type DiscoveryReport, discoveryApi, type Picks } from "@/features/profiles/discoveryApi";
import { useCan } from "@/features/shell/useCan";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";

export interface MissingProgramOfferProps {
	serverId: string;
	gameId: string;
	/** The game's default profile is read only, so the change goes to this server's own profile. */
	linked: boolean;
	canEditServer: boolean;
	/** Off while the page holds unsaved edits of this server. */
	disabled?: boolean;
}

interface OfferProps extends Pick<MissingProgramOfferProps, "serverId" | "gameId" | "disabled"> {
	report: DiscoveryReport;
	step: string;
	missing: string;
}

/** One start-up step whose program the scan did not find, with the programs it found instead. */
function Offer({ serverId, gameId, disabled = false, report, step, missing }: OfferProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const [path, setPath] = useState<string | null>(null);
	const [diff, setDiff] = useState<DiscoveryDiff | null>(null);
	const picks = (): Picks => ({ launch: null, configs: [], program: { step, path: path ?? "" } });
	const fail = (title: string) => (error: unknown) => toast({ title, description: describeError(error).message, tone: "error" });
	const preview = useMutation({
		mutationFn: () => discoveryApi.preview(gameId, report.id, picks()),
		onSuccess: setDiff,
		onError: fail("This program cannot be used"),
	});
	const accept = useMutation({
		mutationFn: () => discoveryApi.accept(gameId, report.id, picks(), diff?.profile_version ?? 0),
		onSuccess: () => {
			setDiff(null);
			toast({ title: "Program changed", tone: "success" });
			void client.invalidateQueries({ queryKey: queryKeys.catalog.all() });
			void client.invalidateQueries({ queryKey: queryKeys.servers.detail(serverId) });
			void client.invalidateQueries({ queryKey: ["servers", "override"] });
		},
		onError: (error) => {
			setDiff(null);
			fail("Could not change the program")(error);
		},
	});

	return (
		<Stack gap="sm">
			<Text>
				The start-up step <strong>{step}</strong> names <code>{missing}</code>, which is not in the server folder.
			</Text>
			<Select
				label={`Program for the step ${step}`}
				showLabel
				placeholder="Choose a found program"
				options={report.executables.map((found) => ({ value: found.path, label: found.path }))}
				{...(path ? { value: path } : {})}
				onValueChange={setPath}
			/>
			<div>
				<Button intent="neutral" disabled={path === null || disabled} pending={preview.isPending} onClick={() => preview.mutate()}>
					Review change for {step}
				</Button>
			</div>
			<AlertDialog
				open={diff !== null}
				onOpenChange={(open) => !open && setDiff(null)}
				title="Start this program instead?"
				description={
					diff?.profile_kind === "server"
						? "Only this server changes, through its own profile."
						: "The default profile of the game changes, for every server that uses it."
				}
				actionLabel="Change program"
				actionPending={accept.isPending}
				onAction={() => accept.mutate()}
			>
				{diff?.program ? (
					<Text>
						Step <strong>{diff.program.step}</strong>: <code>{diff.program.before}</code> becomes <code>{diff.program.after}</code>
					</Text>
				) : null}
			</AlertDialog>
		</Stack>
	);
}

/** Offers a program the scan found when the one of the profile is missing on this server. */
export function MissingProgramOffer({ serverId, gameId, linked, canEditServer, disabled = false }: MissingProgramOfferProps) {
	const may = useCan()("game.manage") && (!linked || canEditServer);
	const overview = useQuery({
		queryKey: queryKeys.catalog.discovery(gameId),
		queryFn: () => discoveryApi.overview(gameId),
		enabled: may,
		retry: false,
	});
	const report = may
		? overview.data?.reports.find((item) => item.state === "pending" && item.server_id === serverId && item.missing_programs.length > 0)
		: undefined;
	if (!report || report.executables.length === 0) {
		return null;
	}
	return (
		<Alert tone="warning" role="note" title="A program is missing">
			<Stack>
				{report.missing_programs.map((program) => (
					<Offer
						key={`${report.id}:${program.step}`}
						serverId={serverId}
						gameId={gameId}
						disabled={disabled}
						report={report}
						step={program.step}
						missing={program.path}
					/>
				))}
			</Stack>
		</Alert>
	);
}
