-- Schema 6: bit 1 of a stored sample's flags byte, set when the track was still at that sample (parked replay). No
-- table changes and no rewrite: every sample stored before this version has the bit clear. The version is what
-- matters: a server that knows only schema 5 refuses this store (TooNew), as its decoder refuses bit 1.
SELECT 1;
