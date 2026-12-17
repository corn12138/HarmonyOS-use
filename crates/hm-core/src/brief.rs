//! Small, allow-listed views. Full records stay local and remain addressable by run and seq.
use crate::HmError;
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub const MAX_BYTES: usize = 2048;

fn code(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| {
        !s.is_empty()
            && s.len() <= 64
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
    })
}

fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn reasons(gaps: &Value) -> Value {
    let mut seen = BTreeSet::new();
    let mut list = vec![];
    for g in items(gaps) {
        let r = code(&g["reason"]).unwrap_or("unclassified");
        if seen.insert(r) && list.len() < 6 {
            list.push(r);
        }
    }
    if seen.len() > list.len() {
        list.push("more_gaps");
    }
    json!(list)
}

fn present(v: &Value) -> bool {
    !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty())
}

fn trim(mut out: Value) -> Value {
    out.as_object_mut().unwrap().retain(|_, v| present(v));
    out
}

pub fn report(raw: &Value) -> Value {
    let d = &raw["diagnostics"];
    let Some(run) = code(&d["run_id"]) else {
        return json!({"ok":false,"verdict":"inconclusive","reason":"verified_diagnostics_required"});
    };
    let ev = items(&d["evidence"]);
    let first_bad = ev.iter().find(|e| {
        (e["outcome"].is_string() && e["outcome"] != "applied")
            || e["detail"]["bundle_matched"] == false
            || e["source"] == "layout"
                && e["value"].is_number()
                && d["failed_step"].is_number()
                && e["step"] == d["failed_step"]
                && d["expected"].is_number()
                && e["value"] != d["expected"]
            || e["source"] == "web.runtime"
            || e["source"] == "web.network"
                && matches!(
                    e["detail"]["category"].as_str(),
                    Some("network_failed" | "http_error")
                )
            || e["source"] == "web.layout"
                && (e["detail"]["hit_mismatch"] == true
                    || e["value"].as_f64().is_some_and(|px| px > 0.0))
            || e["source"] == "web.bridge" && e["value"] == false
    });
    let last_read = ev.iter().rev().find(|e| {
        e["source"] == "layout"
            && (e["detail"]["bundle_matched"] == true && e["outcome"] == "applied"
                || e["value"].is_number())
    });
    let w = &d["web"];
    let cmp = &raw["comparison"];
    let last_action = ev.iter().rev().find(|e| e["source"] == "action");
    let has_readback = last_read
        .is_some_and(|r| last_action.is_none_or(|a| a["seq"].as_u64() < r["seq"].as_u64()));
    let build_known = d["env"]["build_source"].is_string()
        || w["observed_build"].is_string() && w["build_matched"] == true;
    let mut out = json!({
        "run_id":run, "ok":raw["ok"].as_bool(),"verdict":code(&d["verdict"]),
        "readback":has_readback,"build_known":build_known,
        "layer":code(&d["layer"]), "failed_step":d["failed_step"].as_u64(),
        "attempted":d["attempted_actions"].as_u64(),"applied":d["applied_actions"].as_u64(),
        "retry_safe":d["retry_safe"].as_bool(), "elapsed_ms":raw["elapsed_ms"].as_u64(),
        "expected": d["expected"].as_i64(), "actual":d["actual"].as_i64(),
        "evidence_count":ev.len(),"candidate_count":ev.iter().filter(|e| e["candidate"] == true).count(),
        "first_issue_seq":first_bad.and_then(|e| e["seq"].as_u64()),
        "last_read_seq":last_read.and_then(|e| e["seq"].as_u64()),
        "gaps":reasons(&d["gaps"])
    });
    if w.is_object() {
        out["web"] = trim(
            json!({"state":code(&w["state"]),"reason":code(&w["reason"]),
            "build_matched":w["build_matched"].as_bool(),"exceptions":items(&w["exceptions"]).len(),
            "console_errors":items(&w["console_errors"]).len(),"requests":items(&w["requests"]).len(),
            "failed_requests":items(&w["requests"]).iter().filter(|r|matches!(r["category"].as_str(),Some("network_failed"|"http_error"))).count(),
            "max_overflow_css_px":items(&w["layouts"]).iter().filter_map(|l|l["overflow_bottom_css_px"].as_f64()).reduce(f64::max),
            "hit_mismatches":items(&w["layouts"]).iter().filter(|l|l["hit_mismatch"]==true).count()}),
        );
    }
    if cmp.is_object() {
        out["comparison"] = json!({"verdict":code(&cmp["verdict"]),
            "baseline":code(&cmp["baseline_verdict"]),
            "build_changed":items(&cmp["expected_build_changes"]).iter().any(|c|c["dimension"]=="build_source"),
            "changed":items(&cmp["environment_changes"]).iter().filter_map(|c|code(&c["dimension"])).collect::<Vec<_>>(),
            "unknown":items(&cmp["unknown_dimensions"]).iter().filter_map(code).collect::<Vec<_>>()});
    }
    if d["persist_warning"].is_string() {
        out["persisted"] = json!(false);
    }
    let out = trim(out);
    if out.to_string().len() <= MAX_BYTES {
        return out;
    }
    json!({"run_id":run, "ok":false, "verdict":"inconclusive","reason":"summary_budget_exceeded"})
}

pub fn evidence(raw: &Value, seq: u64) -> Result<Value, HmError> {
    let d = &raw["diagnostics"];
    let e = items(&d["evidence"])
        .iter()
        .find(|e| e["seq"].as_u64() == Some(seq));
    if seq == 0 || code(&d["run_id"]).is_none() || e.is_none() {
        return Err(HmError::invalid_action(
            "未找到该运行的证据编号。",
            "请核对 run 和 evidence_seq。",
        ));
    }
    Ok(json!({"run_id":d["run_id"],"event":e}))
}

pub fn live(page: &Value, after: u64) -> Value {
    let mut out = trim(json!({
        "run_id":code(&page["run_id"]), "active":page["active"].as_bool(),
        "next_seq":after, "has_more":page["has_more"] == true, "dropped":page["dropped"].as_u64(),
        "expired_range":page["expired_range"],"first_deviation_seq":page["first_deviation_seq"].as_u64(),
        "stop_reason":code(&page["stop_reason"]), "gaps":reasons(&page["gaps"])
    }));
    let mut groups = Vec::<Value>::new();
    let mut previous: Option<&Value> = None;
    for e in items(&page["events"]) {
        // HiLog stores only pid, level and the redacted tag. This is a count by category,
        // never a claim that two errors had identical original message text.
        let merge = previous.is_some_and(|p| {
            e["source"] == "hilog"
                && p["source"] == "hilog"
                && p["detail"] == e["detail"]
                && p["candidate"] == e["candidate"]
        });
        let mut proposed = groups.clone();
        if merge {
            let g = proposed.last_mut().unwrap();
            g["count"] = json!(g["count"].as_u64().unwrap() + 1);
            g["last_seq"] = e["seq"].clone();
            g["last_ms"] = e["host_mono_ms"].clone();
        } else {
            proposed.push(trim(json!({
                "seq":e["seq"], "ms":e["host_mono_ms"], "source":code(&e["source"]),
                "step":e["step"],"action":code(&e["action"]),"outcome":code(&e["outcome"]),
                "candidate":e["candidate"], "level":code(&e["detail"]["level"]),
                "category":code(&e["detail"]["category"]), "count":1,
                "target_before": e["detail"]["target_before"].as_bool(),
                "target_after":e["detail"]["target_after"].as_bool(),
                "truncated":e["detail"]["truncated"].as_bool(),
            })));
        }
        let mut next = out.clone();
        next["events"] = json!(proposed);
        next["next_seq"] = e["seq"].clone();
        if next.to_string().len() > MAX_BYTES {
            out["has_more"] = json!(true);
            break;
        }
        out = next;
        groups = proposed;
        previous = Some(e);
    }
    if out.get("events").is_none() {
        out["events"] = json!([]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_cursor_and_private_fields() {
        let events: Vec<_> = (1..=100)
            .map(|n| {
                json!({"seq":n,"host_mono_ms":n,
            "source":"action","action":"tap","outcome":"applied","detail":{"text":"secret"}})
            })
            .collect();
        let v = live(
            &json!({"events":events,"expired_range":[1,2],"first_deviation_seq":77}),
            0,
        );
        assert!(v.to_string().len() <= MAX_BYTES && !v.to_string().contains("secret"));
        assert_eq!(v["has_more"], true);
        assert_eq!(v["next_seq"], items(&v["events"]).len());
        assert_eq!(v["first_deviation_seq"], 77);
    }

    #[test]
    fn h5_summary_keeps_geometry_and_issues_without_raw_routes() {
        let raw = json!({"ok":false, "diagnostics":{
            "run_id":"run-1", "verdict":"fail", "layer":"web.network",
            "web":{"state":"ok", "requests":[{"route":"/secret","category":"http_error"}],
                "layouts":[{"overflow_bottom_css_px":42,"hit_mismatch":true}]},
            "evidence":[{"seq":1,"source":"web.network","detail":{"category":"http_ok"}},
                {"seq":2,"source":"web.network","detail":{"category":"http_error"}},
                {"seq":3,"source":"web.layout","value":42}]}});
        let v = report(&raw);
        assert_eq!(v["first_issue_seq"], 2);
        assert_eq!(v["web"]["max_overflow_css_px"], 42.0);
        assert_eq!(v["web"]["hit_mismatches"], 1);
        assert_eq!(v["web"]["failed_requests"], 1);
        assert!(!v.to_string().contains("secret"));
    }

    #[test]
    fn separate_candidate_groups() {
        let ev: Vec<_> = (1..=4)
            .map(|n| {
                json!({"seq":n,"host_mono_ms":n*2,"candidate":n==4,
            "source":"hilog","detail":{"level":"E","tag":"secret"}})
            })
            .collect();
        let v = live(&json!({"events":ev,"expired_range":[1,2]}), 0);
        assert_eq!(v["events"][0]["count"], 3);
        assert_eq!(v["events"][0]["last_ms"], 6);
        assert_eq!(v["events"][1]["candidate"], true);
        assert_eq!(v["next_seq"], 4);
        assert!(!v.to_string().contains("secret"));
    }
}
