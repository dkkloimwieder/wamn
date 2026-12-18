local days = {}
for line in io.lines("/fluent-bit/etc/conf/retention") do
    local severity, duration = line:match("^(%a+) (%d+)$")
    days[severity] = duration
end
local cluster = assert(os.getenv("CLUSTER"):match("^[%w_.%-]+$"))

local replacement = "Invalid log event omitted"

local sources = {}
for line in io.lines("/fluent-bit/etc/conf/sources") do
    local prefix, namespace, container = line:match("^([^_]*)%*_([^_]+)_([^_]+)$")
    sources[container] = {prefix = prefix, namespace = namespace}
end

local month_days = {31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31}

local function valid_time(time)
    local y, m, d, h, min, sec = time:match("^(%d%d%d%d)%-(%d%d)%-(%d%d)T(%d%d):(%d%d):(%d%d)%.%d+Z$")
    if not y then return false end
    y, m, d = tonumber(y), tonumber(m), tonumber(d)
    local last = month_days[m]
    if m == 2 and y % 4 == 0 and (y % 100 ~= 0 or y % 400 == 0) then last = 29 end
    return last and d >= 1 and d <= last
        and tonumber(h) < 24 and tonumber(min) < 60 and tonumber(sec) < 60
end

local function envelope(r)
    if r.schema_version ~= 1 or not days[r.severity] then return false end
    for _, key in ipairs({"event_id", "time", "service", "origin", "message"}) do
        if type(r[key]) ~= "string" then return false end
    end
    if not r.event_id:match("^%x%x%x%x%x%x%x%x%-%x%x%x%x%-7%x%x%x%-%x%x%x%x%-%x%x%x%x%x%x%x%x%x%x%x%x$")
        or not valid_time(r.time) then
        return false
    end
    for _, key in ipairs({"fields_json", "request_body", "response_body"}) do
        if r[key] ~= nil and type(r[key]) ~= "string" then return false end
    end
    if r.truncated ~= nil then
        if type(r.truncated) ~= "table" then return false end
        local n = 0
        for _ in pairs(r.truncated) do
            n = n + 1
            if type(r.truncated[n]) ~= "string" then return false end
        end
    end
    if r.audience == "platform" then return true end
    if r.audience ~= "application" then return false end
    for _, key in ipairs({"org", "env", "project", "app"}) do
        if type(r[key]) ~= "string" or r[key] == "" then return false end
    end
    return r.org:match("^[%w%-]+$")
end

local function trusted_org(namespace, metadata, pattern)
    if not metadata or metadata.name ~= namespace then return end
    local labels = metadata.labels
    if not labels or labels["wamn.dev/org-workloads"] ~= "true" then return end
    local org = labels["wamn.dev/org-name"]
    if not org or org == "" then return end
    if pattern == "*" and labels["wamn.dev/org"] == "true" then return org end
    if pattern == "*--*" and labels["wamn.dev/env"] == "true" then return org end
end

function route(tag, stamp, r)
    local scope = "platform:cluster=" .. cluster
    -- Only Tail creates this tag.
    local pod, namespace, container, id = tag:match(
        "^cri%.var%.log%.containers%.([^_]+)_([^_]+)_([%w%-]+)%-(%x+)%.log$")
    local source = sources[container]
    if not id or #id ~= 64 or not source or pod:sub(1, #source.prefix) ~= source.prefix then
        return -1, stamp, r
    end
    local org = trusted_org(namespace, r.kubernetes_namespace, source.namespace)
    if namespace ~= source.namespace and not org then return -1, stamp, r end
    r.kubernetes, r.kubernetes_namespace = nil, nil
    if envelope(r) and (r.audience == "platform" or org) then
        r.log = nil
        if r.audience == "application" then
            r.org = org
            scope = "apps:org=" .. org
        end
    else
        local time = os.date("!%Y-%m-%dT%H:%M:%S", stamp.sec) .. string.format(".%09dZ", stamp.nsec)
        r = {time = time, message = org and replacement or r.log, severity = "info", audience = "platform",
             bytes = org and #r.log}
    end
    r.cluster, r.namespace, r.pod, r.container = cluster, namespace, pod, container
    r.archive = days[r.severity] .. ":" .. scope .. ":" .. r.time:sub(1, 13)
    return 2, stamp, r
end
