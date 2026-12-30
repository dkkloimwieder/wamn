-- Only active users must have distinct email addresses.
ALTER TABLE platform."user" DROP CONSTRAINT user_email_key;
CREATE UNIQUE INDEX user_active_email ON platform."user" (email) WHERE active;
