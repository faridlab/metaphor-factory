ALTER TABLE spaces ADD COLUMN sign_in TEXT;
ALTER TABLE space_connections ADD COLUMN share_sign_in INTEGER NOT NULL DEFAULT 0 CHECK (share_sign_in IN (0,1));
