# Platform UI

This application owns the Solid 2 shell for the application landing page and the org console.
[Execution](../../docs/architecture/execution.md) owns those rules.
The application uses wfe components from the `web/wfe` submodule and the shared session and transport in `web/runtime`.
The lint, test, and build scripts run `wfe:build` first. Only `tsc` uses the `wfe-source` export condition.
The [workspace configuration](../../pnpm-workspace.yaml) pins the Solid runtime and compiler versions.
The build requires all bundled Solid modules to use the pinned version.

The shell core owns addresses, permission filtering, navigation, and query values.
Its tests cover the shell, Control screens, and control requests.

Session renewal and the cookie transport retain one owner in `web/runtime`.
On an application host, `/` opens the only available app or the saved default after sign-in.
When several apps are available, the chooser lets you open an app or save it as the default.
When no apps are available, the root offers sign-out.
If the org apex has no available app, the root links to available apps on environment hosts.
The landing page uses only `app.mine`, `app.default`, and `control.mine`.
The chooser and empty page give org administrators a link to the org console.
The browser loads the console path in a new page request.
Web redirects that request to `mgmt.<org>.<domain>` and keeps the path and query.
Users sign in separately on the management host because each host has its own session cookie.

DashboardShell and DashboardPanel frame dashboard screens.
Unknown addresses and missing details show one standalone EntryPanel with a heading, one sentence, and a return link.
These pages have no dashboard, sidebar, header, breadcrumbs, or form.
FormView and TableView render forms and record lists through their application-owned bindings.
Create project, Invite user, and Grant membership appear beside the table controls.
Each action opens its own form screen and returns to the owning table after submission.
Cancel shares the form action layout and returns to the same table.
No data entry action opens a modal.

Records supplies wfe pagination for every table, with 25 rows per page.
Projects, users, environments, members, and project access request one server page at a time with cursors.
User detail and membership screens read the selected user and access through `user.access`.
The grant form opened from a user's Memberships screen uses `user.access` to list active projects and their environments.
Workloads, conditions, and live releases come from `env.status`.
Refresh requests fresh data from each table’s owning API.

The environment home uses one `env.status` read for Host replicas, Users with a role, Roles, Memberships, and Workloads tiles.
Host replicas shows the ready and total counts. It warns until the updated, ready, and available counts match the total.
Workloads shows ready and not-ready counts. A workload is ready when its `Ready` condition is `True`.
Missing counts show Unknown. Tiles remain read-only, and the left pane supplies navigation.
The Control home groups these tiles by project, with an environment link above each row.
Each environment uses one status read. A failed read shows Unknown tiles with the error text for that environment.

The left pane follows the address through organization, project, and environment contexts, including direct links, history navigation, and reloads.
SidebarContextSwitcher shows the current context, searches sibling choices, and returns to the parent.
At the organization level, Projects expands to held projects from `control.mine`. Org admins and project admins see Users.
Project context shows expandable Environments and Members. Environment context shows Workloads, Live releases, and Members.
Environment membership screens filter members and view grants and revocations to the current environment.
A viewer with one held project opens that project directly when entering Control. The parent action still returns to the organization.
The Users group contains Project access and Memberships links for the addressed user.

Tables with actions retain separate screens with `scroll="content"` and no outer padding.
The Workloads table uses wfe `rowDetails` to show workload conditions.
These reference tables have no separate screens or routes.
Child tables use wfe defaults without controls or refresh. A child with more than 25 rows shows the shared pagination footer.
Each column shows one fact. Parent tables show counts for growing lists.
Record links use native anchors with the wfe accent color.

Project, User, Environment, and membership records place normal-sized actions beside the title in one shared group.
The project actions read Activate project and Deactivate project.
The user actions read Activate user and Deactivate user.
The environment actions read Activate environment and Deactivate environment.
State cells contain only the value. Pods cells contain only the count.

Sign-in, invitation, recovery, and reset use standalone wfe EntryPanel pages with distinct titles.
Theme and a main landmark wrap each default viewport panel. These pages contain no dashboard Frame.
Identity forms use `@wfe/form` and FormView.

On the management host, web redirects `/` to `/urn:wamn:org:<org>`.
Users without an org or project admin role can sign out there.
Both hosts serve the identity pages. After enrollment or password reset, the browser loads `/` from the current host.
The UI reads the org from `/config.json` and calls `/wamn_control/...` directly on the current host.
It signs in through `/password/session` with `aud=urn:wamn:org:<org>`.
There is no environment chooser or discovery password check.
Breadcrumbs appear on dashboard screens and use literal uppercase text, including record names.
Identity screens omit breadcrumbs.

Each dashboard uses `Theme` from wfe with its unchanged light defaults.
WFE owns the theme properties, styles, fonts, and licenses.
This follows [Adopt the components](../../web/wfe/docs/adoption.md) and [Default theme](../../web/wfe/docs/theme.md).
The application owns dashboard height. EntryPanel owns the centered identity form layout.

The type test keeps `strict` enabled and omits `exactOptionalPropertyTypes`, which the wfe form source does not support.

From the repository root, run `pnpm --filter @wamn/platform-ui lint`, `test`, or `build`.
The build writes `apps/platform_ui/dist`.
The platform UI is a platform asset with no `wamn.k` or package artifact.
[Platform artifacts](../../docs/operations/building.md#platform-artifacts) describes the build.
[Deployment](../../docs/operations/deployment.md#platform-ui-files) describes upload and routing for both hosts.

If the OpenAPI document, types, and wfe build outputs already exist, run these commands from the repository root.

```sh
pnpm --filter @wamn/platform-ui exec tsc --noEmit
pnpm --filter @wamn/platform-ui exec vitest run
pnpm --filter @wamn/platform-ui exec vite build
pnpm exec prettier --check 'apps/platform_ui/src/**/*.{ts,tsx,css}' 'apps/platform_ui/test/**/*.{ts,tsx,mjs}'
```

Run `pnpm --filter @wamn/platform-ui generate:clients` to generate the control OpenAPI types.
Local lint, test, and build generate the OpenAPI documents and the control types.
The platform build writes the OpenAPI documents before it starts the UI build.
