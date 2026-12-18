-- Whether a server that should run is started again after a host reboot. Set from the
-- server's desired state sync; a Woven restart never stops a server whatever it says.

ALTER TABLE servers ADD COLUMN auto_start_on_boot INTEGER NOT NULL DEFAULT 1;
