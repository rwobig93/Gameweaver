-- Which passwords of a server Gameweaver made up. Only those can be shown again; one that a
-- person typed never is, and nothing is known about the passwords that exist already.
ALTER TABLE game_servers ADD COLUMN password_generated BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE game_servers ADD COLUMN admin_password_generated BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE game_servers ADD COLUMN rcon_password_generated BOOLEAN NOT NULL DEFAULT FALSE;
