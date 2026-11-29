-- A profile that already holds (some of) the estimated values: applying them again writes nothing, applying the
-- others writes only those columns (equal to the seed estimate at the default clock pin).
UPDATE athlete_profiles SET threshold_hr = 160, threshold_power = 301, threshold_pace_min_km = 3.97, max_hr = 190;
