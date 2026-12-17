wit_bindgen::generate!({
    world: "wamn:ingress-component/ingress@0.1.0",
    path: [
        "../../../wit/wamn-ingress",
        "../../../wit/wamn-postgres",
        "../../../wit/wamn-node",
        "../../../wit/wamn-operation",
        "../../../wit/wasi-clocks",
        "wit",
    ],
    generate_all,
    async: [
        "export:wasi:http/handler@0.3.0#handle",
        "wamn:ingress/routing@0.1.0#lookup",
        "wamn:ingress/routing@0.1.0#authenticate",
        "wamn:ingress/routing@0.1.0#finish",
        "wamn:operation/operation@0.1.0#invoke",
        "wamn:operation/operation@0.1.0#invoke-write",
        "wamn:operation/operation@0.1.0#sign-result",
    ],
});
