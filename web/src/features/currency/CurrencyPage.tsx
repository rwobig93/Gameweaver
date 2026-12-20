import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { Button, EmptyState, ErrorState, SectionHeader, Skeleton } from "@/components/ui";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { currencyApi } from "./api";
import classes from "./Currency.module.css";
import { LedgerTable } from "./LedgerTable";

const PAGE_SIZE = 25;

/** The caller's balance and ledger; says so when the currency is off. */
export function CurrencyPage() {
	const [offset, setOffset] = useState(0);
	const statement = useQuery({
		queryKey: queryKeys.currency.statement(PAGE_SIZE, offset),
		queryFn: () => currencyApi.statement(PAGE_SIZE, offset),
		placeholderData: (previous) => previous,
	});

	if (statement.isPending) {
		return (
			<div role="status" aria-label="Loading balance">
				<Skeleton shape="block" />
			</div>
		);
	}
	if (statement.isError) {
		const described = describeError(statement.error);
		return (
			<ErrorState
				message={described.message}
				{...(described.requestId ? { requestId: described.requestId } : {})}
				onRetry={() => void statement.refetch()}
			/>
		);
	}
	const data = statement.data;
	if (!data.enabled) {
		return <EmptyState title="Currency is off" description="This server does not use a currency." />;
	}
	const last = Math.min(offset + PAGE_SIZE, data.total);
	return (
		<section aria-label={data.name}>
			<SectionHeader title={data.name} />
			<p>
				Balance: {data.balance} {data.name}
			</p>
			<LedgerTable entries={data.entries} name={data.name} />
			{data.total > PAGE_SIZE ? (
				<div className={classes.pager}>
					<Button disabled={offset === 0} onClick={() => setOffset(Math.max(0, offset - PAGE_SIZE))}>
						Newer
					</Button>
					<span>
						{data.total === 0 ? 0 : offset + 1} to {last} of {data.total}
					</span>
					<Button disabled={last >= data.total} onClick={() => setOffset(offset + PAGE_SIZE)}>
						Older
					</Button>
				</div>
			) : null}
		</section>
	);
}
