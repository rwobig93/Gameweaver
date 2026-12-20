# Currency

Audience: people who install and run Gameweaver

Gameweaver can charge a small currency, called server tokens by default, for creating game servers on hosts you do not own. It is off by default and meant for communities that share hosts and want a simple allowance for how many servers each person can run

## Turn it on

An admin sets these under settings (`PATCH /api/v1/settings`):

| Setting | Default | Meaning |
| --- | --- | --- |
| `currency.enabled` | off | Charge for creating servers and show balances. Off hides every currency screen and skips every check |
| `currency.name` | Server Tokens | What the currency is called, up to 32 characters |
| `currency.starting_balance` | 3 | What a new account starts with, 0 to 1,000,000. The first time an account is charged or looks at its balance it gets this amount |
| `currency.charge_own_hosts` | off | Charge creators on hosts they own too |
| `currency.transfer_moves_cost` | on | Moving a server to a new owner moves its cost to them |

## What a server costs

Every game has a cost per server, 1 by default. People with `game.manage` change it on the game's page or with `PUT /api/v1/games/<id>/currency-cost` and `{"cost": 2}`. A cost is a whole number from 0 to 1,000,000, and 0 makes the game free. A new cost applies to servers created afterwards; a refund always returns what was charged

## What is charged

- Creating a server on a host you do not own costs the game's cost. The create wizard shows the cost on each host and disables hosts you cannot pay for. A create you cannot afford is refused with `402` and `insufficient_currency`
- Creating a server on your own host is free unless `currency.charge_own_hosts` is on
- Deleting a server gives the charge back once, to whoever pays for it at that moment. Deleting it again, or two deletes at the same time, never refund twice
- Transferring ownership moves the charge: the previous owner is refunded and the new owner pays. A new owner who cannot pay is refused with `402` and ownership stays. Turn off `currency.transfer_moves_cost` to leave balances alone

Balances never go below zero, and two creates at the same moment cannot spend the same tokens

## Your balance and history

The balance shows in the top bar while the currency is on and links to your history page (`/account/currency`). `GET /api/v1/me/currency?limit=50&offset=0` returns the same: whether the currency is on, its name, your balance and your transactions, newest first. A debit is negative

| Kind | Meaning |
| --- | --- |
| `grant` | Your starting balance |
| `create` | A server was created |
| `delete_refund` | A server was deleted and the charge returned |
| `ownership_transfer_out` | A server you paid for was handed over and you were refunded |
| `ownership_transfer_in` | A server was handed to you and you took over its cost |
| `admin_adjust` | An administrator added or removed tokens |

## Adjust a balance

People with `user.manage` add or remove tokens with `POST /api/v1/users/<id>/currency/adjust` and `{"amount": 5, "note": "event prize"}`. The amount is -1,000,000 to 1,000,000 and not 0, the note is up to 256 characters, and a removal larger than the balance is refused with `402`. The currency must be on, otherwise the answer is `409` `currency_disabled`. Adjusting a balance does not ask for a fresh second factor, unlike disabling an account. Every adjustment, cost change and transfer is written to the [audit log](audit.md)
