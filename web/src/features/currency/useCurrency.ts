import { useQuery } from "@tanstack/react-query";
import { queryKeys } from "@/lib/api/keys";
import { currencyApi } from "./api";

const BALANCE_REFRESH_MS = 30_000;

/** The caller's balance with one ledger row; `enabled` is false while the currency is off. */
export function useBalance() {
	return useQuery({
		queryKey: queryKeys.currency.statement(1, 0),
		queryFn: () => currencyApi.statement(1, 0),
		staleTime: BALANCE_REFRESH_MS,
		retry: false,
	});
}
