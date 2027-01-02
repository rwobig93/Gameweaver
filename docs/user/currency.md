# Currency

Audience: people who share hosts with others

Gameweaver can charge tokens for creating servers on hosts you do not own. It is off by default

## Turn it on

1. Open **Admin > Settings** and find the currency settings under **Other**
2. Turn on **Currency enabled** and choose **Save changes**

| Setting | Default | Meaning |
| --- | --- | --- |
| Currency enabled | off | Charge for servers and show balances |
| Currency name | Server Tokens | Up to 32 characters |
| Currency starting balance | 3 | What each account starts with |
| Charge on own hosts | off | Also charge on your own hosts |
| Move the cost on ownership transfer | on | The new owner pays for a transferred server |

## Set what a game costs

1. Open the game (needs `game.manage`)
2. Enter **Cost of one server** and choose **Save cost**

The default is 1 and 0 makes the game free. A new cost applies to servers created afterward

## See your balance

The balance shows in the top bar. Select it for your **History**

## What you are charged

- Creating a server on someone else's host costs the game's price. The wizard shows it and grays out hosts you cannot pay for
- Deleting the server refunds it once
- Transferring a server refunds the old owner and charges the new one. A new owner who cannot pay is refused, and the server and both balances stay as they were

A balance never goes below zero

| History entry | Meaning |
| --- | --- |
| `grant` | Your starting balance |
| `create`, `delete_refund` | Server created, or deleted and refunded |
| `ownership_transfer_out`, `ownership_transfer_in` | A server moved to or from you |
| `admin_adjust` | An admin changed your balance |

## Adjust someone's balance

This needs the API and `user.manage`:

`POST /api/v1/users/<id>/currency/adjust` with `{"amount": 5, "note": "event prize"}`

A removal larger than the balance is refused. Each change is in the [audit log](audit.md)

## API

| Call | Purpose |
| --- | --- |
| `GET /api/v1/me/currency` | Your balance and history |
| `PUT /api/v1/games/<id>/currency-cost` | Set a game's price with `{"cost": 2}` |

Back to the [user guide](README.md)
