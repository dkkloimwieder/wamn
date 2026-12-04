//! Shared SQL for provisioning database roles.

use postgres_protocol::escape::escape_literal;

/// Advisory lock key for shared database role setup.
pub const ROLE_BOOTSTRAP_LOCK_KEY: &str = "wamn_role_bootstrap";

/// Create shared roles without login access and refuse existing roles with unsafe attributes.
pub fn ensure_acl_roles_sql(roles: &[&str]) -> String {
    let roles = roles
        .iter()
        .map(|role| escape_literal(role))
        .collect::<Vec<_>>()
        .join(", ");
    let body = format!(
        "DECLARE role_name text;
         BEGIN
             PERFORM pg_advisory_xact_lock(hashtextextended('{ROLE_BOOTSTRAP_LOCK_KEY}', 0));
             FOREACH role_name IN ARRAY ARRAY[{roles}]::text[] LOOP
                 IF NOT EXISTS (SELECT FROM pg_roles WHERE rolname = role_name) THEN
                     EXECUTE format('CREATE ROLE %I NOLOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOINHERIT NOREPLICATION NOBYPASSRLS', role_name);
                 ELSIF EXISTS (SELECT FROM pg_roles WHERE rolname = role_name
                               AND (rolcanlogin OR rolsuper OR rolcreatedb OR rolcreaterole
                                    OR rolinherit OR rolreplication OR rolbypassrls)) THEN
                     RAISE EXCEPTION 'invalid ACL role %', role_name;
                 END IF;
             END LOOP;
         END"
    );
    format!("DO {};", escape_literal(&body))
}
