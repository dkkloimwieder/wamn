import document from "../../target/wamn/platform_ui/control.openapi.json";
import type { Transport } from "@wamn/web-runtime";
import type * as Api from "./generated/wamn_control_org/types.gen.js";
import { hostOperations, requestFields, resultFields, type OperationResult } from "./host-client";
import { value } from "./outcome";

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
  grantMember: requestFields(paths["/wamn_control/member/grant"]),
  current: resultFields(paths["/wamn_control/control/mine"]),
  env: resultFields(paths["/wamn_control/env/list"]).envs.items.properties,
  member: resultFields(paths["/wamn_control/member/list"]).members.items.properties,
  operation: resultFields(paths["/wamn_control/operation/status"]),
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

export const envRoutes = {
  activate: bind<Api.WamnControlEnvActivate0100Data, Api.WamnControlEnvActivate0100Response>("env.activate"),
  deactivate: bind<Api.WamnControlEnvDeactivate0100Data, Api.WamnControlEnvDeactivate0100Response>("env.deactivate"),
  list: bind<Api.WamnControlEnvList0100Data, Api.WamnControlEnvList0100Response>("env.list"),
  status: bind<Api.WamnControlEnvStatus0100Data, Api.WamnControlEnvStatus0100Response>("env.status"),
};
export type EnvListResultEnvs = OperationResult<typeof envRoutes.list>["envs"][number];
export type EnvStatusResult = OperationResult<typeof envRoutes.status>;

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

export interface AdministeredProjectCursor {
  readonly operation: "control.mine" | "project.list";
  readonly value: string;
}

export async function listAdministeredProjects(
  transport: Transport,
  { limit, cursor }: { limit?: number; cursor?: AdministeredProjectCursor } = {},
) {
  const page = limit === undefined ? {} : { limit };
  const input = (operation: AdministeredProjectCursor["operation"]) =>
    cursor?.operation === operation ? { ...page, cursor: cursor.value } : page;
  const mine = value(await control.mine(transport, [input("control.mine")]));
  if (mine.org_admin) {
    const result = value(await project.list(transport, [input("project.list")]));
    return {
      ...result,
      next_cursor: result.next_cursor ? { operation: "project.list" as const, value: result.next_cursor } : null,
      restarted: cursor !== undefined && cursor.operation !== "project.list",
    };
  }
  return {
    ...mine,
    projects: mine.projects.filter((entry) => entry.project_admin).map((entry) => ({ name: entry.project })),
    next_cursor: mine.next_cursor ? { operation: "control.mine" as const, value: mine.next_cursor } : null,
    restarted: cursor !== undefined && cursor.operation !== "control.mine",
  };
}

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
  activate: bind<Api.WamnControlUserActivate0100Data, Api.WamnControlUserActivate0100Response>("user.activate"),
  deactivate: bind<Api.WamnControlUserDeactivate0100Data, Api.WamnControlUserDeactivate0100Response>("user.deactivate"),
  invite: bind<Api.WamnControlUserInvite0100Data, Api.WamnControlUserInvite0100Response>("user.invite"),
  list: bind<Api.WamnControlUserList0100Data, Api.WamnControlUserList0100Response>("user.list"),
};
export type UserListResult = OperationResult<typeof user.list>;
export type UserListResultUsers = OperationResult<typeof user.list>["users"][number];
