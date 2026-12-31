import document from "../../../packages/target/wamn/platform_ui/control.openapi.json";
import type * as Api from "./generated/control/types.gen.js";
import { hostOperations, requestFields, resultFields, type OperationResult } from "./host-client";

const { bind, controlHolds } = hostOperations(document);
export { controlHolds };

const paths = document.paths;
export const controlFields = {
  deploy: requestFields(paths["/wamn_control/app/deploy"]),
  stop: requestFields(paths["/wamn_control/app/stop"]),
  rollback: requestFields(paths["/wamn_control/app/rollback"]),
  diff: requestFields(paths["/wamn_control/schema/diff"]),
  apply: requestFields(paths["/wamn_control/schema/apply"]),
  createProject: requestFields(paths["/wamn_control/project/create"]),
  inviteUser: requestFields(paths["/wamn_control/user/invite"]),
  createRole: requestFields(paths["/wamn_control/role/create"]),
  edgeDevice: resultFields(paths["/wamn_control/edge_device/list"]).devices.items.properties,
  connection: resultFields(paths["/wamn_control/connection/list"]).connections.items.properties,
  connectionGet: resultFields(paths["/wamn_control/connection/get"]),
  connectionEvent: resultFields(paths["/wamn_control/connection/events"]).events.items.properties,
  role: resultFields(paths["/wamn_control/role/list"]).roles.items.properties,
  permission: resultFields(paths["/wamn_control/permission/list"]).operations.items.properties,
  roleUser: resultFields(paths["/wamn_control/user_role/list"]).users.items.properties,
  grantMember: requestFields(paths["/wamn_control/member/grant"]),
  current: resultFields(paths["/wamn_control/control/mine"]),
  env: resultFields(paths["/wamn_control/env/list"]).envs.items.properties,
  member: resultFields(paths["/wamn_control/member/list"]).members.items.properties,
  operation: resultFields(paths["/wamn_control/operation/status"]),
  project: resultFields(paths["/wamn_control/project/list"]).projects.items.properties,
  user: resultFields(paths["/wamn_control/user/list"]).users.items.properties,
  status: resultFields(paths["/wamn_control/env/status"]),
};

export const appRoutes = {
  mine: bind<Api.WamnControlAppMine0100Data, Api.WamnControlAppMine0100Response>("app.mine"),
  setDefault: bind<Api.WamnControlAppDefault0100Data, Api.WamnControlAppDefault0100Response>("app.default"),
  deploy: bind<Api.WamnControlAppDeploy0100Data, Api.WamnControlAppDeploy0100Response>("app.deploy"),
  stop: bind<Api.WamnControlAppStop0100Data, Api.WamnControlAppStop0100Response>("app.stop"),
  rollback: bind<Api.WamnControlAppRollback0100Data, Api.WamnControlAppRollback0100Response>("app.rollback"),
};
export type AppMineResult = OperationResult<typeof appRoutes.mine>;

export const control = {
  mine: bind<Api.WamnControlControlMine0100Data, Api.WamnControlControlMine0100Response>("control.mine"),
};
export type ControlMineResult = OperationResult<typeof control.mine>;

export const finishAuthorization = bind<
  Api.WamnControlConnectionFinishAuthorization0100Data,
  Api.WamnControlConnectionFinishAuthorization0100Response
>("connection.finish_authorization");

export const envRoutes = {
  activate: bind<Api.WamnControlEnvActivate0100Data, Api.WamnControlEnvActivate0100Response>("env.activate"),
  configure: bind<Api.WamnControlEnvConfigure0100Data, Api.WamnControlEnvConfigure0100Response>("env.configure"),
  deactivate: bind<Api.WamnControlEnvDeactivate0100Data, Api.WamnControlEnvDeactivate0100Response>("env.deactivate"),
  document: bind<Api.WamnControlEnvDocument0100Data, Api.WamnControlEnvDocument0100Response>("env.document"),
  list: bind<Api.WamnControlEnvList0100Data, Api.WamnControlEnvList0100Response>("env.list"),
  operationStatus: bind<Api.WamnControlEnvOperationStatus0100Data, Api.WamnControlEnvOperationStatus0100Response>(
    "env.operation_status",
  ),
  status: bind<Api.WamnControlEnvStatus0100Data, Api.WamnControlEnvStatus0100Response>("env.status"),
};
export type EnvironmentDocument = OperationResult<typeof envRoutes.document>;
export type EnvListResultEnvs = OperationResult<typeof envRoutes.list>["envs"][number];
export type EnvStatusResult = OperationResult<typeof envRoutes.status>;

export const projectEnv = {
  deactivate: bind<Api.WamnControlProjectEnvDeactivate0100Data, Api.WamnControlProjectEnvDeactivate0100Response>(
    "project_env.deactivate",
  ),
};

export const member = {
  grant: bind<Api.WamnControlMemberGrant0100Data, Api.WamnControlMemberGrant0100Response>("member.grant"),
  list: bind<Api.WamnControlMemberList0100Data, Api.WamnControlMemberList0100Response>("member.list"),
  revoke: bind<Api.WamnControlMemberRevoke0100Data, Api.WamnControlMemberRevoke0100Response>("member.revoke"),
};
export type MemberListResultMembers = OperationResult<typeof member.list>["members"][number];

export const operation = {
  status: bind<Api.WamnControlOperationStatus0100Data, Api.WamnControlOperationStatus0100Response>("operation.status"),
};
export type OperationStatusResult = OperationResult<typeof operation.status>;

export const orgAdmin = {
  grant: bind<Api.WamnControlOrgAdminGrant0100Data, Api.WamnControlOrgAdminGrant0100Response>("org_admin.grant"),
  revoke: bind<Api.WamnControlOrgAdminRevoke0100Data, Api.WamnControlOrgAdminRevoke0100Response>("org_admin.revoke"),
};

export const project = {
  activate: bind<Api.WamnControlProjectActivate0100Data, Api.WamnControlProjectActivate0100Response>(
    "project.activate",
  ),
  create: bind<Api.WamnControlProjectCreate0100Data, Api.WamnControlProjectCreate0100Response>("project.create"),
  deactivate: bind<Api.WamnControlProjectDeactivate0100Data, Api.WamnControlProjectDeactivate0100Response>(
    "project.deactivate",
  ),
  list: bind<Api.WamnControlProjectList0100Data, Api.WamnControlProjectList0100Response>("project.list"),
};
export type ProjectListResultProjects = OperationResult<typeof project.list>["projects"][number];

export const projectAdmin = {
  grant: bind<Api.WamnControlProjectAdminGrant0100Data, Api.WamnControlProjectAdminGrant0100Response>(
    "project_admin.grant",
  ),
  revoke: bind<Api.WamnControlProjectAdminRevoke0100Data, Api.WamnControlProjectAdminRevoke0100Response>(
    "project_admin.revoke",
  ),
};

export const schema = {
  apply: bind<Api.WamnControlSchemaApply0100Data, Api.WamnControlSchemaApply0100Response>("schema.apply"),
  diff: bind<Api.WamnControlSchemaDiff0100Data, Api.WamnControlSchemaDiff0100Response>("schema.diff"),
  reset: bind<Api.WamnControlSchemaReset0100Data, Api.WamnControlSchemaReset0100Response>("schema.reset"),
};

export const user = {
  access: bind<Api.WamnControlUserAccess0100Data, Api.WamnControlUserAccess0100Response>("user.access"),
  activate: bind<Api.WamnControlUserActivate0100Data, Api.WamnControlUserActivate0100Response>("user.activate"),
  deactivate: bind<Api.WamnControlUserDeactivate0100Data, Api.WamnControlUserDeactivate0100Response>("user.deactivate"),
  invite: bind<Api.WamnControlUserInvite0100Data, Api.WamnControlUserInvite0100Response>("user.invite"),
  list: bind<Api.WamnControlUserList0100Data, Api.WamnControlUserList0100Response>("user.list"),
};
export type UserAccessResult = OperationResult<typeof user.access>;
export type UserListResult = OperationResult<typeof user.list>;
export type UserListResultUsers = OperationResult<typeof user.list>["users"][number];

export const edgeDevice = {
  list: bind<Api.WamnControlEdgeDeviceList0100Data, Api.WamnControlEdgeDeviceList0100Response>("edge_device.list"),
  revoke: bind<Api.WamnControlEdgeDeviceRevoke0100Data, Api.WamnControlEdgeDeviceRevoke0100Response>(
    "edge_device.revoke",
  ),
};

export const integrationTypes = bind<
  Api.WamnControlIntegrationTypeList0100Data,
  Api.WamnControlIntegrationTypeList0100Response
>("integration_type.list");
export const externalSystems = bind<
  Api.WamnControlExternalSystemList0100Data,
  Api.WamnControlExternalSystemList0100Response
>("external_system.list");
export type IntegrationType = OperationResult<typeof integrationTypes>["integration_types"][number];
export type ExternalSystem = OperationResult<typeof externalSystems>["external_systems"][number];

export const connection = {
  copy: bind<Api.WamnControlConnectionCopy0100Data, Api.WamnControlConnectionCopy0100Response>("connection.copy"),
  list: bind<Api.WamnControlConnectionList0100Data, Api.WamnControlConnectionList0100Response>("connection.list"),
  get: bind<Api.WamnControlConnectionGet0100Data, Api.WamnControlConnectionGet0100Response>("connection.get"),
  events: bind<Api.WamnControlConnectionEvents0100Data, Api.WamnControlConnectionEvents0100Response>(
    "connection.events",
  ),
  test: bind<Api.WamnControlConnectionTest0100Data, Api.WamnControlConnectionTest0100Response>("connection.test"),
  deactivate: bind<Api.WamnControlConnectionDeactivate0100Data, Api.WamnControlConnectionDeactivate0100Response>(
    "connection.deactivate",
  ),
  authorize: bind<Api.WamnControlConnectionAuthorize0100Data, Api.WamnControlConnectionAuthorize0100Response>(
    "connection.authorize",
  ),
  write: bind<Api.WamnControlConnectionWrite0100Data, Api.WamnControlConnectionWrite0100Response>("connection.write"),
  setCredential: bind<
    Api.WamnControlConnectionSetCredential0100Data,
    Api.WamnControlConnectionSetCredential0100Response
  >("connection.set_credential"),
  activate: bind<Api.WamnControlConnectionActivate0100Data, Api.WamnControlConnectionActivate0100Response>(
    "connection.activate",
  ),
};
export type ConnectionDetails = OperationResult<typeof connection.get>;
export type ConnectionEventsResult = OperationResult<typeof connection.events>;

export const connectionApp = {
  grant: bind<Api.WamnControlConnectionAppGrant0100Data, Api.WamnControlConnectionAppGrant0100Response>(
    "connection_app.grant",
  ),
  revoke: bind<Api.WamnControlConnectionAppRevoke0100Data, Api.WamnControlConnectionAppRevoke0100Response>(
    "connection_app.revoke",
  ),
};

export const role = {
  list: bind<Api.WamnControlRoleList0100Data, Api.WamnControlRoleList0100Response>("role.list"),
  create: bind<Api.WamnControlRoleCreate0100Data, Api.WamnControlRoleCreate0100Response>("role.create"),
  activate: bind<Api.WamnControlRoleActivate0100Data, Api.WamnControlRoleActivate0100Response>("role.activate"),
  deactivate: bind<Api.WamnControlRoleDeactivate0100Data, Api.WamnControlRoleDeactivate0100Response>("role.deactivate"),
};
export type RoleRow = OperationResult<typeof role.list>["roles"][number];

export const permission = {
  list: bind<Api.WamnControlPermissionList0100Data, Api.WamnControlPermissionList0100Response>("permission.list"),
  grant: bind<Api.WamnControlPermissionGrant0100Data, Api.WamnControlPermissionGrant0100Response>("permission.grant"),
  revoke: bind<Api.WamnControlPermissionRevoke0100Data, Api.WamnControlPermissionRevoke0100Response>(
    "permission.revoke",
  ),
};
export type PermissionRow = OperationResult<typeof permission.list>["operations"][number];

export const userRole = {
  list: bind<Api.WamnControlUserRoleList0100Data, Api.WamnControlUserRoleList0100Response>("user_role.list"),
  grant: bind<Api.WamnControlUserRoleGrant0100Data, Api.WamnControlUserRoleGrant0100Response>("user_role.grant"),
  revoke: bind<Api.WamnControlUserRoleRevoke0100Data, Api.WamnControlUserRoleRevoke0100Response>("user_role.revoke"),
};
export type UserRoleRow = OperationResult<typeof userRole.list>["users"][number];
