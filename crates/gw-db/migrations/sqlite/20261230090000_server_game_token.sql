-- Token of the company behind the game, sealed like the passwords. Gameweaver never makes one up.
ALTER TABLE game_servers ADD COLUMN game_token_secret_id TEXT REFERENCES secrets (id) ON DELETE SET NULL;
