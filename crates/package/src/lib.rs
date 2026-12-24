//! Authored package declarations, compiled operation contracts, and package identities.

mod attachment;
pub mod canonical_name;
pub mod changes;
pub mod client_package_name;
mod component_declaration;
pub mod event_topic;
pub mod local_operation;
pub mod manifest;
mod operation_type;
mod package;
pub mod package_schema;
pub mod package_version;
mod palette;
pub mod record_history;
pub mod registered_operation;
mod route_identity;
pub mod row_operation;
pub mod schema;
mod signed_file_read;
mod text_name;

pub use attachment::{
    AttachmentAuthPolicy, INVALID_ATTACHMENT_AUTH_POLICY_REFUSAL, PAT_AUTHENTICATION_MODE,
    RouteAuthModes, SESSION_AUTHENTICATION_MODE, ServingAttachment, parse_attachment_auth_policy,
};
pub use component_declaration::{
    ComponentConnection, ComponentConnectionAlias, ComponentConnectionType, ComponentDeclaration,
    ComponentOperationDeclaration, ComponentParameterDeclaration, ComponentPortDeclaration,
    ConnectionMode,
};
pub use operation_type::OperationType;
pub use package::{
    CONTROL_PACKAGE_ID, PackageCoordinate, PackageName, ParsePackageNameError, WORKFLOW_PACKAGE_ID,
    validate_canonical_operation_for_package,
};
pub use palette::{
    PALETTE_DESCRIPTOR_ANNOTATION, PALETTE_PACKAGE_ID, PALETTE_PACKAGE_VERSION, palette_package,
};
pub use route_identity::{
    OperationContract, OperationDescription, RecordContract, StatementDescription, StatementValue,
    operation_token, operation_token_from_wit_name, sealed_operation_reference,
};
pub use row_operation::RowOperation;
pub use signed_file_read::{
    MAX_SIGNED_FILE_SECONDS, SIGNED_FILE_READS, SignedFileField, SignedFileRead,
    SignedFileReadError, SignedFileReads, SignedFileResultClass,
};

pub use text_name::{is_contract_path, is_snake_name};

/// An invalid package identity or operation reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageIdentityError {
    message: String,
}

impl std::fmt::Display for PackageIdentityError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for PackageIdentityError {}

pub mod operation_contract;
