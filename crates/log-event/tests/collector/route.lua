local days = {}
for line in io.lines("/settings/retention") do
    local severity, duration = line:match("^(%a+) (%d+)$")
    days[severity] = duration
end
local cluster = assert(os.getenv("CLUSTER"):match("^[%w_.%-]+$"))

local function envelope(r)
    if r.schema_version ~= 1 or not days[r.severity] then return false end
    for _, key in ipairs({"event_id", "time", "service", "origin", "message"}) do
        if type(r[key]) ~= "string" then return false end
    end
    if not r.event_id:match("^%x%x%x%x%x%x%x%x%-%x%x%x%x%-7%x%x%x%-%x%x%x%x%-%x%x%x%x%x%x%x%x%x%x%x%x$")
        or not r.time:match("^%d%d%d%d%-%d%d%-%d%dT%d%d:%d%d:%d%d%.%d+Z$") then
        return false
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
    if envelope(r) then
        r.log = nil
        if r.audience == "application" then scope = "apps:org=" .. r.org end
    else
        local time = os.date("!%Y-%m-%dT%H:%M:%S", stamp.sec) .. string.format(".%09dZ", stamp.nsec)
        r = {time = time, message = r.log, severity = "info", audience = "platform"}
    end
    r.archive = days[r.severity] .. ":" .. scope .. ":" .. r.time:sub(1, 13)
    return 2, stamp, r
end
