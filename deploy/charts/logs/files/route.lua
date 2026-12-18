local days = {}
for line in io.lines("/fluent-bit/etc/conf/retention") do
    local severity, duration = line:match("^(%a+) (%d+)$")
    days[severity] = duration
end
local cluster = assert(os.getenv("CLUSTER"):match("^[%w_.%-]+$"))

local sources = {}
for line in io.lines("/fluent-bit/etc/conf/sources") do
    local prefix, namespace, container = line:match("^([^_]*)%*_([^_]+)_([^_]+)$")
    sources[container] = {prefix = prefix, namespace = namespace}
end

local function slug(value)
    return value and #value <= 40 and value:match("^[a-z0-9%-]+$")
        and not value:match("^%-") and not value:match("%-$") and not value:match("%-%-")
end

local function selected(pod, namespace, container)
    local source = sources[container]
    if not source or pod:sub(1, #source.prefix) ~= source.prefix then return false end
    local pattern = source.namespace
    if namespace == pattern then return true end
    local org, env = namespace:match("^(.+)%-%-(.+)$")
    if pattern == "*" then
        org = namespace
    elseif pattern ~= "*--*" or not slug(env) or env == "mgmt" then
        return false
    end
    return slug(org) and org ~= "platform" and org ~= "hosts" and org ~= "cert-manager"
        and org ~= "default" and org ~= "wamn" and not org:match("^wamn%-") and not org:match("^kube%-")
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

function route(tag, stamp, r)
    local scope = "platform:cluster=" .. cluster
    -- Only Tail creates this tag. The JSON parser can replace any record field.
    local pod, namespace, container, id = tag:match(
        "^cri%.var%.log%.containers%.([^_]+)_([^_]+)_([%w%-]+)%-(%x+)%.log$")
    if id and #id == 64 and selected(pod, namespace, container) and envelope(r) then
        r.log = nil
        if r.audience == "application" then scope = "apps:org=" .. r.org end
    else
        local time = os.date("!%Y-%m-%dT%H:%M:%S", stamp.sec) .. string.format(".%09dZ", stamp.nsec)
        r = {time = time, message = r.log, severity = "info", audience = "platform"}
    end
    r.cluster, r.namespace, r.pod, r.container = cluster, namespace, pod, container
    r.archive = days[r.severity] .. ":" .. scope .. ":" .. r.time:sub(1, 13)
    return 2, stamp, r
end
