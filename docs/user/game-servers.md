# Game servers

Audience: people who install and run Gameweaver

Each game server has a desired state: running or stopped. Starting or stopping a server sets it, and Woven on the host keeps the server in that state on its own, also while the host cannot reach the Gameweaver server

## Auto start and crash restart

Woven checks every game server when it starts and every 10 seconds after that

| What happened | What Woven does |
| --- | --- |
| Woven restarted or was updated and the server kept running | Re-attaches to it. The server is never restarted, stopped or started a second time |
| The server should run and is not running | Starts it |
| The server crashed (it ended without a stop request) | Restarts it after a short wait, see below |
| The host rebooted | Starts the server again if **auto start on boot** is on. A reboot is not a crash: it does not count toward the crash limit and sends no crash notification |
| The server runs although it should be stopped | Leaves it running and reports it on the host. Woven never stops a server on its own |
| A command is working on the server, such as an install, update or stop | Waits until the command finishes |

### Crash restarts

A crashed server is restarted after 5 seconds, then 15 seconds, 45 seconds, 2 minutes and 5 minutes for further crashes. After 5 restarts within 10 minutes Woven stops restarting it and the server shows as crashed. Start the server again to clear this. The count survives Woven restarts, so restarting Woven does not reset the limit

### Auto start on boot

Auto start on boot decides whether a server that should run comes back after the host reboots. It is on by default. When it is off, the server stays stopped after a reboot until you start it. It has no effect when only Woven restarts: Woven restarts never stop servers

## What happens when the Gameweaver server is unreachable

Woven keeps managing the servers it already knows: it restarts crashed servers and brings servers back after a reboot. It never downloads anything while offline. Start and stop requests made while a host is offline reach it as soon as it reconnects

Back to the [user guide](README.md)
