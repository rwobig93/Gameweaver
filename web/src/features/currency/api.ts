import { api, unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/gen/schema";

export type CurrencyStatement = components["schemas"]["CurrencyStatement"];
export type LedgerEntry = components["schemas"]["LedgerEntry"];
export type GameCost = components["schemas"]["GameCost"];

/** Largest cost of one server of a game. */
export const MAX_COST = 1_000_000;

/** Calls behind the balance badge, the ledger page and the game cost field. */
export class CurrencyApi {
	public async statement(limit: number, offset: number): Promise<CurrencyStatement> {
		return unwrap(await api.GET("/api/v1/me/currency", { params: { query: { limit, offset } } }));
	}

	public async gameCost(gameId: string): Promise<GameCost> {
		return unwrap(await api.GET("/api/v1/games/{id}/currency-cost", { params: { path: { id: gameId } } }));
	}

	public async setGameCost(gameId: string, cost: number): Promise<GameCost> {
		return unwrap(await api.PUT("/api/v1/games/{id}/currency-cost", { params: { path: { id: gameId } }, body: { cost } }));
	}
}

export const currencyApi = new CurrencyApi();
