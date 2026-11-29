//! Registry statements shared by identity and environment operations.

pub const PROJECT_IN_ORG_SQL: &str = "SELECT EXISTS (SELECT FROM registry.project p JOIN registry.org o ON o.id=p.org \
     WHERE p.org=$1 AND p.id=$2 AND p.active AND o.active)";
