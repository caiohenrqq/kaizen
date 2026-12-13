use serde_json::Value;

/// Reports only known API error types and numeric HTTP statuses from Claude's result.
pub(crate) fn api_error(result: &Value) -> String {
    let status = result["api_error_status"]
        .as_u64()
        .filter(|status| (100..=599).contains(status));
    let kind = result["api_error_type"].as_str().filter(|kind| {
        matches!(
            *kind,
            "invalid_request_error"
                | "authentication_error"
                | "billing_error"
                | "permission_error"
                | "not_found_error"
                | "conflict_error"
                | "request_too_large"
                | "rate_limit_error"
                | "api_error"
                | "timeout_error"
                | "overloaded_error"
        )
    });
    match (status, kind) {
        (Some(status), kind) => format!(". API error {status}, {}", kind.unwrap_or("unknown type")),
        (None, Some(kind)) => format!(". API error {kind}"),
        (None, None) => String::new(),
    }
}
