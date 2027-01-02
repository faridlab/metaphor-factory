ALTER TABLE space_connections ADD COLUMN contracts TEXT NOT NULL DEFAULT '[]' CHECK(json_valid(contracts));
