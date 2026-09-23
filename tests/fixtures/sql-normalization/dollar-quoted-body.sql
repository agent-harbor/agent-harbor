CREATE FUNCTION touch_updated_at() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    -- this comment is part of the function body and therefore of the meat
    NEW.updated_at := now();  /* so is this one */
    RETURN NEW;
END
$$;
-- tagged form; an inner $$ does not close it
CREATE FUNCTION noop() RETURNS void LANGUAGE sql AS $fn$ SELECT '$$ -- x' $fn$; -- gone
