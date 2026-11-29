//! Remove PUBLIC database connection privileges during provisioning.

/// Revoke PUBLIC `CONNECT` from every CONNECTABLE database in this cluster.
///
/// Database privileges apply to the whole cluster. The provisioner can revoke
/// them while connected to the project database.
///
/// The revocation includes `template1` because it accepts connections.
/// It skips `template0` because it does not accept connections.
///
/// The provisioner skips databases whose privileges already exclude PUBLIC
/// `CONNECT`. PostgreSQL warns if the provisioner lacks the right to revoke
/// a grant.
pub fn revoke_public_connect_base_grants_sql() -> &'static str {
    "DO $$ DECLARE database_name text; BEGIN \
       FOR database_name IN SELECT d.datname FROM pg_database d \
          WHERE d.datallowconn AND EXISTS ( \
            SELECT FROM aclexplode(COALESCE(d.datacl, acldefault('d', d.datdba))) acl \
             WHERE acl.grantee = 0 AND acl.privilege_type = 'CONNECT') LOOP \
         EXECUTE format('REVOKE CONNECT ON DATABASE %I FROM PUBLIC', database_name); \
       END LOOP; \
     END $$;"
}
