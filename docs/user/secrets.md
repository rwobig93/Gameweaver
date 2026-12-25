# Secrets and keys

Audience: people who install and run Gameweaver

Gameweaver encrypts the secrets it stores with one key, the key-encryption key (KEK). Back it up: without it those secrets are lost

## Back up the key

1. Find the key file (table below)
2. Copy it somewhere safe and apart from database backups, such as a password manager

Anyone with the key and a database backup can read the secrets

| Install | Key file |
| --- | --- |
| Linux | `/etc/gameweaver/kek` |
| Docker | `/config/kek` |
| Windows | `%ProgramData%\Gameweaver\kek` |

Keep the key out of the data directory. The server warns at start if it is inside

## Restore the key

Copy the file back before the server starts, then restrict it again

On Linux:

```bash
sudo install -m 0400 -o <service-user> <backup-file> /etc/gameweaver/kek
```

On Windows, in an elevated PowerShell:

```powershell
Copy-Item <backup-file> "$env:ProgramData\Gameweaver\kek"
icacls "$env:ProgramData\Gameweaver\kek" /inheritance:r /grant:r "*S-1-5-18:F" "*S-1-5-32-544:F" "*S-1-3-4:F"
```

If the service does not run as `LocalSystem`, also give its account read access:

```powershell
icacls "$env:ProgramData\Gameweaver\kek" /grant "<service-account>:R"
```

## Create the key yourself

The server or installer creates the key on first start. To create it by hand on Linux:

```bash
sudo gw-server secrets init-kek --out /etc/gameweaver/kek
```

```bash
sudo chown <service-user> /etc/gameweaver/kek
```

On Windows, in an elevated PowerShell:

```powershell
gw-server secrets init-kek
```

Then give the service account (`NT SERVICE\GameweaverServer` for the zip install) read access as shown above. For Docker, create the file in the folder your `gw_kek` secret reads from. `init-kek` never overwrites a file

## Rotate the key

1. Stop the server
2. Create the new key:

   ```bash
   gw-server secrets init-kek --out /etc/gameweaver/kek.new
   ```

3. Re-encrypt the secrets:

   ```bash
   gw-server secrets rotate-kek --new-kek-file /etc/gameweaver/kek.new
   ```

4. Replace the old key:

   ```bash
   mv /etc/gameweaver/kek.new /etc/gameweaver/kek
   ```

5. Start the server and back up the new key

On Windows, use `"$env:ProgramData\Gameweaver\kek.new"` in steps 2 and 3, then `Move-Item -Force "$env:ProgramData\Gameweaver\kek.new" "$env:ProgramData\Gameweaver\kek"`

Database backups made before the rotation still need the old key

## Where the server looks for the key

The first one found is used:

1. The file named by `security.kek_file`
2. The systemd credential `gw-kek`
3. The Docker secret `gw_kek`
4. A file named `kek` next to the config file

A new key is created only when the database holds no secrets yet

## Fix start-up errors

| Message | Fix |
| --- | --- |
| `no key-encryption key was found and none could be created at <path>` | Run the printed `init-kek` command with write access, or set `security.kek_file` |
| `no key-encryption key was found at <path>, but the database holds <n> encrypted secrets` | Restore the key to that path |
| `the key-encryption key <path> (id <id>) does not match <n> encrypted secrets` | Restore the matching key, or finish step 4 of the rotation |
| `the key-encryption key <path> is inside the data directory` | Move it to the config directory and update `security.kek_file` |

## Limits

Root or an administrator on the server host can read the key. Encryption protects database copies and backups, not a compromised host

Back to the [user guide](README.md)
