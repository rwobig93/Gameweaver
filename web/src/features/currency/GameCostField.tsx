import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import { useState } from "react";
import { Button, FormRow, Text, TextField, useToast } from "@/components/ui";
import { sessionClient } from "@/features/shell/session";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { currencyApi, MAX_COST } from "./api";
import { useBalance } from "./useCurrency";

export interface GameCostFieldProps {
	gameId: string;
}

const SESSION_FRESH_MS = 30_000;

function parseCost(text: string): number | null {
	if (!/^\d{1,7}$/.test(text)) {
		return null;
	}
	const value = Number(text);
	return value <= MAX_COST ? value : null;
}

/** What one server of the game costs, editable with `game.manage`; renders nothing while the currency is off. */
export function GameCostField({ gameId }: GameCostFieldProps) {
	const client = useQueryClient();
	const { toast } = useToast();
	const balance = useBalance();
	const session = useQuery({ queryKey: queryKeys.session.all(), queryFn: () => sessionClient.load(), staleTime: SESSION_FRESH_MS });
	const permissions = session.data?.permissions;
	const canManage = permissions?.admin === true || permissions?.verbs.includes("game.manage") === true;
	const cost = useQuery({
		queryKey: queryKeys.currency.gameCost(gameId),
		queryFn: () => currencyApi.gameCost(gameId),
		enabled: balance.data?.enabled === true,
	});
	const [draft, setDraft] = useState<string | null>(null);
	const save = useMutation({
		mutationFn: (value: number) => currencyApi.setGameCost(gameId, value),
		onSuccess: (saved) => {
			client.setQueryData(queryKeys.currency.gameCost(gameId), saved);
			setDraft(null);
			toast({ title: "Server cost saved", tone: "success" });
		},
		onError: (error) => toast({ title: "Could not save the cost", description: describeError(error).message, tone: "error" }),
	});

	if (!balance.data?.enabled || !cost.data) {
		return null;
	}
	const { name } = balance.data;
	const text = draft ?? String(cost.data.cost);
	const parsed = parseCost(text);
	if (!canManage) {
		return (
			<Text>
				Cost of one server: {cost.data.cost} {name}
			</Text>
		);
	}
	return (
		<form
			onSubmit={(event) => {
				event.preventDefault();
				if (parsed !== null) {
					save.mutate(parsed);
				}
			}}
		>
			<FormRow
				actions={
					<Button type="submit" pending={save.isPending} disabled={parsed === null || parsed === cost.data.cost}>
						Save cost
					</Button>
				}
			>
				<TextField
					label={`Cost of one server (${name})`}
					inputMode="numeric"
					value={text}
					error={parsed === null ? `Enter a whole number from 0 to ${MAX_COST.toLocaleString("en-US")}` : undefined}
					onChange={(event) => setDraft(event.target.value)}
				/>
			</FormRow>
		</form>
	);
}
