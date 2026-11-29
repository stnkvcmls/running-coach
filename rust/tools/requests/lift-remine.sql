UPDATE activities SET mean_max_json = '[1]' WHERE id = 877;
UPDATE activities SET mean_max_json = '{"power":{"5":300.0,"15":280.0},"distance_efforts":{"5K":1500.0}}' WHERE id IN (1, 2);
UPDATE activities SET mean_max_json = '{"power":{"5":320.0},"distance_efforts":{"5K":1400.0,"10K":3000.0}}' WHERE id IN (3, 4);
