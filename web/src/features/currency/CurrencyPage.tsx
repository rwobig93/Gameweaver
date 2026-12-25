import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { PageHeader, PageLayout, Section } from "@/components/layout";
import { Button, EmptyState, ErrorState, Skeleton, Text } from "@/components/ui";
import { useBreadcrumbs } from "@/features/shell/Breadcrumbs";
import { describeError } from "@/lib/api/describeError";
import { queryKeys } from "@/lib/api/keys";
import { currencyApi } from "./api";
import { LedgerTable } from "./LedgerTable";

const PAGE_SIZE = 25;

/** The caller's balance and ledger; says so when the currency is off. */
export function CurrencyPage() {
	const [offset, setOffset] = useState(0);
	const breadcrumbs = useBreadcrumbs();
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
		return (
			<PageLayout width="form">
				<PageHeader title="Currency" breadcrumbs={breadcrumbs} />
				<EmptyState title="Currency is off" description="This server does not use a currency." />
			</PageLayout>
		);
	}
	const last = Math.min(offset + PAGE_SIZE, data.total);
	return (
		<PageLayout width="form">
			<PageHeader title={data.name} breadcrumbs={breadcrumbs} description={`Balance: ${data.balance} ${data.name}`} />
			<Section
				title="History"
				flush
				footer={
					data.total > PAGE_SIZE ? (
						<>
							<Text as="span" tone="muted" size="sm">
								{offset + 1} to {last} of {data.total}
							</Text>
							<Button intent="neutral" disabled={offset === 0} onClick={() => setOffset(Math.max(0, offset - PAGE_SIZE))}>
								Newer
							</Button>
							<Button intent="neutral" disabled={last >= data.total} onClick={() => setOffset(offset + PAGE_SIZE)}>
								Older
							</Button>
						</>
					) : undefined
				}
			>
				<LedgerTable entries={data.entries} name={data.name} />
			</Section>
		</PageLayout>
	);
}
