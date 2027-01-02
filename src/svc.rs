//! lp-svc 的业务侧:body 构造 / 发消息(SSE) / 会话列表。
//! 刻意不引 TLS 依赖:发请求交给宿主 curl 子进程(实测纯 TLS 就能拿 200 SSE,
//! 不需要 curl-impersonate 的指纹伪装)。

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};

use serde_json::{json, Value};

pub const UA: &str = "Mozilla/5.0 (Linux; Android 9; E900V22C Build/PPR1.180610.011; wv) \
AppleWebKit/537.36 (KHTML, like Gecko) Version/4.0 Chrome/83.0.4103.120 Safari/537.36";

// cookie 文件：<RT_HOME>/doubao-svc/cookies.json，可用 RT_COOKIE_FILE 覆盖
pub fn cookie_file() -> String {
    std::env::var("RT_COOKIE_FILE").unwrap_or_else(|_| {
        crate::platform::home()
            .join("doubao-svc/cookies.json")
            .to_string_lossy()
            .into_owned()
    })
}

const BOT_ID: &str = "7338286299411103781";
const LAST_SECTION: &str = "38454970447430146";
const LAST_MSG_INDEX: i64 = 1309;
const FP: &str = "verify_mx7dyywu_aTRPM89G_TbpF_435X_BrIp_esBYJFxb3yII";
const TEA_UUID: &str = "7715461138468963891";

pub fn uuid4() -> String {
    let mut b = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// 16 位十进制随机串：web 前端新建会话时 `local_conversation_id` 的格式是
/// `local_<16位数字>`（实测 2026-12-28 抓包 `local_2458523511201828`），
/// 传 uuid 会被服务端判非法，返回 710022004。
/// 本机 web 身份的 device_id：必须和 completion_url 里 query 的 device_id 同源（web_device.txt），
/// 否则 body 的 atp.local_device_id 与请求 URL 自称的 device_id 不一致，带 selected_device_id 时
/// 服务端判参数非法（710020202）。真抓包里 atp.local_device_id == URL device_id == 7715015901381035556。
fn local_web_dev() -> String {
    let home = std::env::var("RT_HOME").unwrap_or_else(|_| ".".to_string());
    let p = format!("{}/devlink/web_device.txt", home);
    if let Ok(t) = std::fs::read_to_string(&p) {
        let s = t.trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    let p2 = format!("{}/devlink/apiq.txt", home);
    if let Ok(t) = std::fs::read_to_string(&p2) {
        for kv in t.trim().split('&') {
            if let Some(v) = kv.strip_prefix("device_id=") {
                return v.trim().to_string();
            }
        }
    }
    String::new()
}

/// 本机 web 身份的 app id：与 completion_url 里的 aid 一致（497858），不要取 apiq 的设备 aid(1072024)
fn local_web_aid() -> String {
    "497858".to_string()
}

pub fn rand16() -> String {
    let mut b = [0u8; 8];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    let mut n: u64 = 0;
    for x in b {
        n = n.wrapping_mul(256).wrapping_add(x as u64);
    }
    format!("{:016}", n % 10_000_000_000_000_000)
}

pub fn cookie_header() -> Result<String, String> {
    // 优先吃"整条 raw cookie"（<RT_HOME>/doubao-svc/cookie_raw.txt，单行 `a=1; b=2`）：
    // 从真实浏览器抓包里抄下来的那份最全（含 msToken / user_token / odin_tt），
    // 比我们从 json 里拼的更容易过服务端风控。
    let raw_path = crate::platform::home().join("doubao-svc/cookie_raw.txt");
    if let Ok(s) = std::fs::read_to_string(&raw_path) {
        let s = s.trim().to_string();
        if s.contains("sessionid=") && s.contains("=") {
            return Ok(s);
        }
    }
    let txt = std::fs::read_to_string(cookie_file()).map_err(|e| format!("cookie: {e}"))?;
    let arr: Vec<Value> = serde_json::from_str(&txt).map_err(|e| format!("cookie json: {e}"))?;
    let mut out = Vec::new();
    for c in arr {
        if let (Some(n), Some(v)) = (c.get("name").and_then(|x| x.as_str()), c.get("value").and_then(|x| x.as_str())) {
            out.push(format!("{n}={v}"));
        }
    }
    if out.is_empty() {
        return Err("cookie empty".into());
    }
    Ok(out.join("; "))
}

/// 运行时覆盖：<RT_HOME>/devlink/fp.txt 存 s_v_web_id（fp 必须与它一致，否则服务端 verify）；
/// <RT_HOME>/devlink/web_id.txt 可覆盖 tea_uuid / web_id。都没有就用编译期默认值。
fn rt_fp() -> String {
    std::fs::read_to_string(crate::platform::devlink_file("fp.txt"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| s.len() > 8)
        .unwrap_or_else(|| FP.to_string())
}

fn rt_web_id() -> String {
    std::fs::read_to_string(crate::platform::devlink_file("web_id.txt"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| TEA_UUID.to_string())
}

/// 服务端反爬三件套里的 msToken：优先 devlink/mstoken.txt，其次从 raw cookie 里捞。
fn rt_ms_token() -> String {
    if let Ok(s) = std::fs::read_to_string(crate::platform::devlink_file("mstoken.txt")) {
        let s = s.trim().to_string();
        if !s.is_empty() {
            return s;
        }
    }
    let raw = std::fs::read_to_string(crate::platform::home().join("doubao-svc/cookie_raw.txt")).unwrap_or_default();
    if let Some(p) = raw.find("msToken=") {
        let rest = &raw[p + 8..];
        let end = rest.find(';').unwrap_or(rest.len());
        return rest[..end].trim().to_string();
    }
    String::new()
}

/// web 端 device_id（不是设备级 device_id）：优先 devlink/web_device.txt。
fn rt_web_device() -> String {
    std::fs::read_to_string(crate::platform::devlink_file("web_device.txt"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| s.len() > 6)
        .unwrap_or_default()
}

pub fn completion_url(tab: &str) -> String {
    let (fp, wid) = (rt_fp(), rt_web_id());
    let dev = rt_web_device();
    let mst = rt_ms_token().replace('=', "%3D");
    let qs = format!(
        "aid=497858&device_id={dev}&device_platform=web&doubao_device_platform=web&doubao_pc_version=3.52.2\
&fp={fp}&language=zh&msToken={mst}&os=windows&pc_version=3.52.2&pkg_type=release_version&real_aid=497858\
&region=CN&samantha_web=1&sys_region=CN&tea_uuid={wid}&tz_name=Asia%2FShanghai\
&use-olympus-account=1&version_code=20800&web_id={wid}&web_platform=browser&web_tab_id={tab}"
    );
    format!("https://www.doubao.com/chat/completion?{qs}")
}

fn web_qs(tab: &str) -> String {
    format!(
        "version_code=20800&language=zh&device_platform=web&doubao_device_platform=web&aid=497858\
&os=android&real_aid=497858&pkg_type=release_version&device_id=&pc_version=3.48.5\
&doubao_pc_version=3.48.5&web_id={TEA_UUID}&tea_uuid={TEA_UUID}&region=CN&sys_region=CN\
&samantha_web=1&web_platform=browser&use-olympus-account=1&web_tab_id={tab}"
    )
}

pub fn prepare_upload_url(tab: &str) -> String {
    format!("https://www.doubao.com/alice/resource/prepare_upload?{}", web_qs(tab))
}

pub fn prehandle_url(tab: &str) -> String {
    format!(
        "https://www.doubao.com/alice/message/pre_handle_v2_without_conv?{}",
        web_qs(tab)
    )
}

/// 附件的 identifier 必须在 pre_handle 与 chat/completion 里用同一个值，服务端才认领
pub fn file_url_url(tab: &str) -> String {
    format!("https://www.doubao.com/alice/message/get_file_url?{}", web_qs(tab))
}

pub fn file_url_body(uri: &str) -> String {
    json!({"uris": [uri], "type": "image"}).to_string()
}

pub fn prehandle_body(
    name: &str,
    uri: &str,
    md5: &str,
    size: u64,
    identifier: &str,
    mid: &str,
    pre_gen: &str,
) -> String {
    json!({
        "uplink_entity": {
            "entity_type": 2,
            "entity_content": {
                "file": {
                    "file_name": name,
                    "key": uri,
                    "md5": md5,
                    "file_type": 2,
                    "image": {"key": uri},
                    "size": size
                },
                "image": {"key": uri}
            },
            "identifier": identifier
        },
        "bot_id": BOT_ID,
        "local_message_id": mid,
        "pre_generate_id": pre_gen
    })
    .to_string()
}

/// 带图片附件的 body：图片块(10052)在前，文本块(10000)在后（与 web 前端实测一致）
pub fn body_of_imgs(cid: &str, txt: &str, imgs: &[Value]) -> (String, String) {
    body_of_imgs_ex(cid, txt, imgs, "", "")
}

/// 带设备选择：selected_device_id 直接放进 body（本机自己发，不是 300 派活）
pub fn body_of_imgs_ex(cid: &str, txt: &str, imgs: &[Value], sdev: &str, sapp: &str) -> (String, String) {
    let (bs, mid) = body_of_ex(cid, txt, sdev, sapp);
    if imgs.is_empty() {
        return (bs, mid);
    }
    let mut v: Value = serde_json::from_str(&bs).unwrap_or(json!({}));
    let mut blocks: Vec<Value> = Vec::new();
    for im in imgs {
        let uri = im.get("uri").and_then(|x| x.as_str()).unwrap_or("");
        if uri.is_empty() {
            continue;
        }
        let name = im.get("name").and_then(|x| x.as_str()).unwrap_or("image.png");
        let w = im.get("width").and_then(|x| x.as_u64()).unwrap_or(0);
        let h = im.get("height").and_then(|x| x.as_u64()).unwrap_or(0);
        let fmt = im.get("format").and_then(|x| x.as_str()).unwrap_or("png");
        let ident = im
            .get("identifier")
            .and_then(|x| x.as_str())
            .map(|x| x.to_string())
            .unwrap_or_else(uuid4);
        blocks.push(json!({
            "block_type": 10052,
            "content": {
                "attachment_block": {"attachments": [{
                    "type": 1,
                    "identifier": ident,
                    "image": {"name": name, "uri": uri,
                        "image_ori": {"url": "", "width": w, "height": h, "format": fmt, "url_formats": {}}},
                    "parse_state": 0, "review_state": 1, "upload_status": 1, "progress": 100, "src": ""
                }]},
                "pc_event_block": ""
            },
            "block_id": uuid4(), "parent_id": "", "meta_info": [], "extra_info": {}, "append_fields": []
        }));
    }
    let n = blocks.len();
    if let Some(cb) = v
        .get_mut("messages")
        .and_then(|x| x.as_array_mut())
        .and_then(|a| a.get_mut(0))
        .and_then(|m| m.get_mut("content_block"))
        .and_then(|x| x.as_array_mut())
    {
        for (i, b) in blocks.into_iter().enumerate() {
            cb.insert(i, b);
        }
        if txt.trim().is_empty() && cb.len() > n {
            cb.truncate(n);
        }
    }
    (v.to_string(), mid)
}

/// 断流续拉：web 前端不调新接口，而是把同一个 completion 重发一次，
/// 只在 option 里加 recovery_option{is_recovery, req_create_time_sec}，
/// messages 用原来那条（同一个 local_message_id / block_id）。
/// 上游认出是同一任务，不重新生成，把这条回答从头重放完。
/// start_seq=0 表示全量重放，实测断流后 24 秒拿到完整 4866 字。
pub fn body_recall(cid: &str, txt: &str, mid: &str, bid: &str, create_ms: i64, uniq: &str) -> String {
    let mut v: Value = serde_json::from_str(&body_of(cid, txt).0).unwrap_or_else(|_| json!({}));
    if let Some(m0) = v.get_mut("messages").and_then(|x| x.as_array_mut()).and_then(|a| a.get_mut(0)) {
        m0["local_message_id"] = json!(mid);
        if let Some(b0) = m0
            .get_mut("content_block")
            .and_then(|x| x.as_array_mut())
            .and_then(|a| a.get_mut(0))
        {
            b0["block_id"] = json!(bid);
        }
    }
    if let Some(opt) = v.get_mut("option").and_then(|x| x.as_object_mut()) {
        opt.insert("create_time_ms".into(), json!(create_ms));
        opt.insert("unique_key".into(), json!(uniq));
        opt.insert("reply_unique_key".into(), json!(uniq));
        opt.insert("start_seq".into(), json!(0));
        opt.insert(
            "recovery_option".into(),
            json!({"is_recovery": true, "req_create_time_sec": create_ms / 1000, "append_sse_event_scene": 0}),
        );
    }
    v.to_string()
}

pub fn body_of_ex(cid: &str, txt: &str, sdev: &str, sapp: &str) -> (String, String) {
    let mid = uuid4();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    // 空会话 id 时服务端要新建会话，字段写法有几种口径，用 RT_NEWCONV 试：
    //   lcid(默认) = conversation_id 空 + local_conversation_id=uuid
    //   zero       = conversation_id "0"
    //   absent     = client_meta 里不带 conversation_id 键
    let ncmode = std::env::var("RT_NEWCONV").unwrap_or_default();
    let mut drop_cid_key = false;
    let (cid_f, lcid_f) = if cid.is_empty() {
        match ncmode.as_str() {
            "zero" => ("0".to_string(), String::new()),
            "absent" => {
                drop_cid_key = true;
                (String::new(), String::new())
            }
            _ => (String::new(), format!("local_{}", rand16())),
        }
    } else {
        (cid.to_string(), String::new())
    };
    let mut v = json!({
        "client_meta": {
            "conversation_id": cid_f,
            "local_conversation_id": lcid_f,
            "bot_id": BOT_ID,
            // 新建会话（cid 空）不能带别的会话的历史指针：服务端会判会话状态不一致
            // 直接返回 shark_admin verify(710022004)。老会话仍用固定指针。
            "last_section_id": if cid.is_empty() { String::new() } else { LAST_SECTION.to_string() },
            "last_message_index": if cid.is_empty() { Value::Null } else { json!(LAST_MSG_INDEX) },
            "local_permissions": [
                {"permission_name": "ACCESS_COARSE_LOCATION", "status": 0},
                {"permission_name": "ACCESS_FINE_LOCATION", "status": 0},
                {"permission_name": "ACCESS_BACKGROUND_LOCATION", "status": 0}
            ]
        },
        "messages": [{
            "local_message_id": mid,
            "content_block": [{
                "block_type": 10000,
                "content": {
                    "text_block": {"text": txt, "icon_url": "", "icon_url_dark": "", "summary": "", "text_block_scene": 0},
                    "pc_event_block": ""
                },
                "block_id": uuid4(),
                "parent_id": "",
                "meta_info": [],
                "extra_info": {},
                "append_fields": []
            }],
            "message_status": 0
        }],
        "option": {
            "send_message_scene": "", "create_time_ms": now_ms, "collect_id": "",
            // 真抓包里这两个键恒存在（空串），缺了容易落到 invalid param
            "shared_app_id": "", "shared_app_name": "",
            "is_audio": false, "answer_with_suggest": false, "agent_mode": 1, "tts_switch": false,
            "need_deep_think": 9, "click_clear_context": false, "from_suggest": false,
            "is_regen": false, "is_replace": false, "is_from_click_option": false,
            "is_from_click_softlink": false, "disable_sse_cache": false, "select_text_action": "",
            "is_select_text": false, "resend_for_regen": false, "no_replace_for_regen": false, "scene_type": 0,
            "unique_key": uuid4(), "start_seq": 0,
            "sse_recv_event_options": {"support_chunk_delta": true}, "support_lazy_fetch_stream": true,
            "need_create_conversation": cid.is_empty(), "regen_query_id": [], "edit_query_id": [],
            "regen_instruction": "", "message_from": 0, "is_ai_playground": false, "is_old_user": true,
            "queue_client_state": {"queue_enabled": true, "queue_is_empty": true, "queue_submit_mode": 2},
            "message_storage_type": 0, "connector_info_list": [],
            "model_config": {"model_item_key": "9", "model_extra_params": {"total_window_size": "256000"}, "reasoning_effort": 3}
        },
        "user_context": [],
        "ext": {
            "agent_mode": "1", "use_deep_think": "9",
            "general_task_param": "{\"server_do_compare\":true}", "collection_id": "",
            "is_finish": "1", "commerce_credit_config_enable": "0"
        }
    });
    // 新建会话：整段切到"新建"口径（照 2027-01-01 豆包TV debug 版真抓包）。
    // 真值结论：新会话与老会话是同一档位（agent_mode=1 / need_deep_think=10002 /
    // model_item_key="auto_tier_auto" / effort=8 / mode_id="3" / conversation_mode="2"），
    // 区别只在 need_create_conversation=true + conversation_init_option/ext + client_meta 空指针。
    // 2026-12-28 那套 agent_mode=2/need_deep_think=0/model_item_key="0"/effort=4 已过期，别再照抄。
    // 选设备：RT_TARGET_DEVICE / RT_TARGET_APP（命令行 `--select-device` 会先把名字解析成 id 写进环境变量）。
    // 新会话和老会话都要带 selected_device_id：2027-01-01 豆包TV debug 版真抓包里老会话同样是完整
    // general_task_param + agent_task_param，只发极简 {"server_do_compare":true} 时消息落云端 vefaas 沙箱。
    let sec = now_ms / 1000;
        let mid2 = v
            .get("messages")
            .and_then(|x| x.as_array())
            .and_then(|a| a.get(0))
            .and_then(|m| m.get("local_message_id"))
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string();
        // 设备既可由调用方显式给（命令行 --select-device / HTTP /send 的 selected_device_id），
        // 也可由 RT_TARGET_DEVICE / RT_TARGET_APP 兜底
        let tgt_dev = if sdev.trim().is_empty() {
            std::env::var("RT_TARGET_DEVICE").unwrap_or_default().trim().to_string()
        } else {
            sdev.trim().to_string()
        };
        let tgt_app = if sapp.trim().is_empty() {
            std::env::var("RT_TARGET_APP").unwrap_or_else(|_| "1072024".to_string())
        } else {
            sapp.trim().to_string()
        };
        let mut atp = json!({
            "runtime_type": 1, "folder_name": "", "device_name": "", "workspace": "",
            "local_app_id": local_web_aid(), "local_device_id": local_web_dev()
        });
        let mut ti = json!({
            "schema_version": 1, "selected_device": {}, "agents_md": {"files": [], "state": 2},
            "localConnectors": [], "project_context": {}
        });
        if !tgt_dev.is_empty() {
            atp["selected_device_id"] = json!(tgt_dev);
            // 2027-01-01 真抓包（/root/tv_new_body.json）里 atp.selected_app_id 是字符串 "1072024"；
            // 传数字服务端判 710020202 common invalid param
            atp["selected_app_id"] = json!(tgt_app.trim().to_string());
            ti["selected_device"] = json!({
                "app_id": tgt_app.parse::<i64>().unwrap_or(1072024),
                "device_id": tgt_dev, "device_class": 2
            });
        }
        let gtp = json!({
            "action": 0, "thread_local_message_id": [mid2], "project_id": "",
            "runtime_type": 1, "agent_task_param": atp,
            "task_input_json": ti.to_string(), "server_do_compare": true
        });
        // 老会话（带 cid）也要带 selected_device_id，否则仍旧落云端沙箱
        if !tgt_dev.is_empty() {
            if let Some(opt) = v.get_mut("option").and_then(|x| x.as_object_mut()) {
                opt.insert("general_task_param".into(), gtp.clone());
            }
            if let Some(ext) = v.get_mut("ext").and_then(|x| x.as_object_mut()) {
                ext.insert("general_task_param".into(), json!(gtp.to_string()));
            }
        }
        if cid.is_empty() {
        if let Some(opt) = v.get_mut("option").and_then(|x| x.as_object_mut()) {
            // 档位：照 2027-01-01 豆包TV debug 版真实抓包（新会话 need_create_conversation=true / cid 空）。
            // 真值里新会话与老会话同档：agent_mode=1、need_deep_think=10002、
            // model_item_key="auto_tier_auto"、reasoning_effort=8、mode_id="3"、conversation_mode="2"。
            opt.insert("agent_mode".into(), json!(1));
            opt.insert("need_deep_think".into(), json!(10002));
            opt.insert(
                "model_config".into(),
                json!({"model_item_key": "auto_tier_auto", "model_extra_params": {}, "reasoning_effort": 8}),
            );
            opt.insert(
                "conversation_init_option".into(),
                json!({"project_id": "", "need_ack_conversation": true}),
            );
            opt.insert(
                "conversation_init_ext".into(),
                json!({
                    "agent_task_param": atp.to_string(),
                    "model_item_key": "auto_tier_auto",
                    "reasoning_effort": "8",
                    "mode_id": "3"
                }),
            );
            opt.insert(
                "recovery_option".into(),
                json!({"is_recovery": false, "req_create_time_sec": sec, "append_sse_event_scene": 0}),
            );
            opt.insert("related_deleted_message_ids".into(), json!({}));
            opt.insert("general_task_param".into(), gtp.clone());
            opt.insert(
                "aggregate_params".into(),
                json!({
                    "mention_skill_list": "[]", "mention_plugin_list": "[]", "mention_ext": "[{}]",
                    "conversation_mode": "2", "mode_id": "3", "model_item_key": "auto_tier_auto",
                    "agent_mode": "1", "reasoning_effort": "8", "provider_id": ""
                }),
            );
            opt.insert("conversation_mode".into(), json!(2));
        }
        if let Some(ext) = v.get_mut("ext").and_then(|x| x.as_object_mut()) {
            ext.insert("agent_mode".into(), json!("1"));
            ext.insert("use_deep_think".into(), json!("10002"));
            ext.insert("general_task_param".into(), json!(gtp.to_string()));
            ext.insert(
                "conversation_init_option".into(),
                json!("{\"project_id\":\"\",\"need_ack_conversation\":true}"),
            );
            ext.insert("sub_conv_firstmet_type".into(), json!("1"));
        }
    }
    if drop_cid_key {
        if let Some(m) = v.get_mut("client_meta").and_then(|x| x.as_object_mut()) {
            m.remove("conversation_id");
        }
    }
    // 调试：RT_DUMP_BODY=1 时把最终 body 落到 RT_HOME/last_body_<new|cid>.json，便于与真抓包逐字段 diff
    let out = v.to_string();
    if std::env::var("RT_DUMP_BODY").map(|x| !x.is_empty()).unwrap_or(false) {
        let home = std::env::var("RT_HOME").unwrap_or_else(|_| ".".to_string());
        let tag = if cid.is_empty() { "new".to_string() } else { cid.to_string() };
        let _ = std::fs::write(format!("{}/last_body_{}.json", home, tag), &out);
    }
    (out, mid)
}

/// 不带设备选择的兼容入口（等价于不给 selected_device_id，走环境变量兜底）
pub fn body_of(cid: &str, txt: &str) -> (String, String) {
    body_of_ex(cid, txt, "", "")
}

/// 发给 qjs 签名线程的入参
pub fn sign_payload(url: &str, body: &str, cookie: &str) -> String {
    json!({"url": url, "body": body, "cookie": cookie}).to_string()
}

fn conv_of_body(body: &str) -> String {
    serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            let m = v.get("client_meta")?;
            m.get("conversation_id")
                .and_then(|x| x.as_str())
                .or_else(|| m.get("local_conversation_id").and_then(|x| x.as_str()))
                .map(|s| s.to_string())
        })
        .unwrap_or_default()
}

fn curl_args(url: &str, body: &str, accept: &str, extra: &[&str]) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "-sN".into(),
        "-w".into(),
        "\n__HTTP_CODE__:%{http_code}\n".into(),
        "-H".into(),
        "Content-Type: application/json; encoding=utf-8".into(),
        "-H".into(),
        format!("Accept: {accept}"),
        "-H".into(),
        "Accept-Language: zh-CN,zh;q=0.9".into(),
        "-H".into(),
        "Origin: https://www.doubao.com".into(),
        "-H".into(),
        format!("User-Agent: {UA}"),
        "-H".into(),
        "agw-js-conv: str, str".into(),
        "-H".into(),
        format!("Cookie: {}", cookie_header().unwrap_or_default()),
    ];
    a.push("-H".into());
    a.push(format!("Referer: https://www.doubao.com/chat/{}", conv_of_body(body)));
    for e in extra {
        a.push("-H".into());
        a.push(e.to_string());
    }
    a.push("--data-binary".into());
    a.push(body.to_string());
    a.push(url.to_string());
    a
}

fn code_of_last_line(last: &str) -> u16 {
    last.rsplit("__HTTP_CODE__:").next().unwrap_or("0").trim().parse().unwrap_or(0)
}

/// 从任意 JSON 里递归收集文本字段与 "message_id"
fn walk(v: &Value, texts: &mut Vec<String>, mid: &mut String) {
    match v {
        Value::Object(o) => {
            for (k, x) in o {
                match (k.as_str(), x) {
                    ("text" | "content" | "delta" | "text_delta", Value::String(s)) => texts.push(s.clone()),
                    ("message_id", Value::String(s)) if mid.is_empty() && s.len() >= 10 => *mid = s.clone(),
                    ("message_id", Value::Number(n)) if mid.is_empty() => {
                        let s = n.to_string();
                        if s.len() >= 10 {
                            *mid = s;
                        }
                    }
                    _ => walk(x, texts, mid),
                }
            }
        }
        Value::Array(a) => {
            for x in a {
                walk(x, texts, mid);
            }
        }
        _ => {}
    }
}

/// 从一帧里抽"增量正文",给 /chat 流式用。
/// 两种载体并存(2026-12-09 抓帧核实):闲聊/长回复走 `CHUNK_DELTA {"text":...}`,
/// 任务型走 `STREAM_CHUNK → patch_value.content_block[].content.text_block.text`,
/// 同一条流里两者交错且不重复 → 两种都取,按到达顺序拼。
/// 别用 walk 那套宽口径:它会把 ext.tts_content、用户原文一起捞出来。
pub fn delta_of(ev: &str, data: &str) -> Option<String> {
    if ev == "CHUNK_DELTA" {
        let v: Value = serde_json::from_str(data).ok()?;
        let t = v.get("text").and_then(|x| x.as_str())?.to_string();
        return if t.is_empty() { None } else { Some(t) };
    }
    if ev != "STREAM_CHUNK" {
        return None;
    }
    let v: Value = serde_json::from_str(data).ok()?;
    let mut out = String::new();
    collect_blocks(&v, &mut out);
    if out.is_empty() {
        return None;
    }
    Some(out)
}

/// 思考阶段没有正文,但帧里会带 thinking_block 的 streaming_title / unfold_streaming_title,
/// 拿它当状态行的标签;拿不到就返回 None(前端显示"等候回复")。
pub fn thinking_of(data: &str) -> Option<String> {
    let v: Value = serde_json::from_str(data).ok()?;
    let mut out: Option<String> = None;
    find_title(&v, &mut out);
    out
}

fn find_title(v: &Value, out: &mut Option<String>) {
    match v {
        Value::Object(o) => {
            for (k, x) in o {
                if k == "streaming_title" || k == "unfold_streaming_title" {
                    if let Some(s) = x.as_str() {
                        let t = s.trim();
                        if !t.is_empty() {
                            *out = Some(t.chars().take(40).collect());
                        }
                    }
                }
                find_title(x, out);
            }
        }
        Value::Array(a) => {
            for x in a {
                find_title(x, out);
            }
        }
        _ => {}
    }
}

fn collect_blocks(v: &Value, out: &mut String) {
    match v {
        Value::Object(o) => {
            if let Some(Value::Array(blocks)) = o.get("content_block") {
                for b in blocks {
                    if let Some(t) = b
                        .get("content")
                        .and_then(|c| c.get("text_block"))
                        .and_then(|t| t.get("text"))
                        .and_then(|x| x.as_str())
                    {
                        out.push_str(t);
                    }
                }
            }
            for (_, x) in o {
                collect_blocks(x, out);
            }
        }
        Value::Array(a) => {
            for x in a {
                collect_blocks(x, out);
            }
        }
        _ => {}
    }
}

/// 发消息:签名后 POST,流式读 SSE(同步口径,正文截 4000 字)
pub fn send_sse(url: &str, body: &str, timeout_s: u64) -> Value {
    let mut v = send_sse_sink(url, body, timeout_s, &mut |_, _| {});
    if let Some(o) = v.as_object_mut() {
        if let Some(t) = o.get("text").and_then(|x| x.as_str()).map(|s| s.chars().take(4000).collect::<String>()) {
            o.insert("text".into(), json!(t));
        }
    }
    v
}

/// 带帧回调的版本:每解析出一帧合法 data 就交给 sink(异步通道用它落盘)
pub fn send_sse_sink(url: &str, body: &str, timeout_s: u64, sink: &mut dyn FnMut(&str, &str)) -> Value {
    let t0 = std::time::Instant::now();
    // RT_DUMP_SSE=1 时把每帧原始 data 落到 RT_HOME/sse_dump.log，用来核对文本抽取口径
    let dump_on = std::env::var("RT_DUMP_SSE").map(|v| v != "0" && !v.is_empty()).unwrap_or(false);
    if dump_on {
        let _ = std::fs::remove_file(crate::platform::home().join("sse_dump.log"));
    }
    let mut cmd = Command::new("curl");
    cmd.args(["--max-time", &timeout_s.to_string()]);
    cmd.args(curl_args(url, body, "text/event-stream", &[]));
    cmd.stdout(Stdio::piped()).stderr(Stdio::null());
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return json!({"ok": false, "stage": "curl", "err": e.to_string()}),
    };
    let stdout = child.stdout.take().unwrap();
    let mut lines = BufReader::new(stdout).lines();

    let mut evname = String::new();
    let mut data_buf = String::new();
    let mut chunks = 0u64;
    let mut events = 0u64;
    let mut last_data = String::new();
    let mut texts: Vec<String> = Vec::new();
    let mut mid = String::new();
    let mut err: Option<Value> = None;
    let mut last = String::new();
    let mut bad_frames = 0u64;
    let mut conv_srv = String::new();

    // 一帧的边界是空行;data 可能被拆成多行(SSE 允许多条 data: 行,按 \n 拼),
    // 之前逐行当独立 JSON 解析,大帧会被整条丢掉 → 长回复缺段。
    macro_rules! take_frame {
        () => {{
            let ev = evname.clone();
            let data = data_buf.trim().to_string();
            data_buf.clear();
            evname.clear();
            if data.is_empty() || data == "{}" {
            } else if let Ok(d) = serde_json::from_str::<Value>(&data) {
                if ev == "STREAM_ERROR" || d.get("error_code").is_some() {
                    err = Some(d.clone());
                } else {
                    events += 1;
                    // 不带 conversation_id 发出去时，新会话 id 只在流里出现，抽第一处回给调用方
                    if conv_srv.is_empty() {
                        if let Some(p) = data.find("\"conversation_id\":") {
                            let rest = &data[p + 18..];
                            let cand: String = rest
                                .trim_start()
                                .trim_start_matches('"')
                                .chars()
                                .take_while(|c| c.is_ascii_digit())
                                .collect();
                            if cand.len() >= 10 {
                                conv_srv = cand;
                            }
                        }
                    }
                    sink(&ev, &data);
                    if dump_on {
                        use std::io::Write;
                        if let Ok(mut f) = std::fs::OpenOptions::new()
                            .create(true)
                            .append(true)
                            .open(crate::platform::home().join("sse_dump.log"))
                        {
                            let _ = writeln!(f, "### {}\n{}", ev, data);
                        }
                    }
                    last_data = data.chars().take(240).collect();
                    if ev == "STREAM_CHUNK" {
                        chunks += 1;
                        walk(&d, &mut texts, &mut mid);
                    } else if ev == "CHUNK_DELTA" {
                        // 服务端会在流中途切成这种精简增量事件，正文只放在顶层 text；
                        // 不接这一段，长回答（尤其带图）会被截成半句
                        if let Some(t) = d.get("text").and_then(|x| x.as_str()) {
                            if !t.is_empty() {
                                texts.push(t.to_string());
                            }
                        }
                    }
                }
            } else {
                bad_frames += 1;
            }
        }};
    }

    while let Some(Ok(line)) = lines.next() {
        if !line.is_empty() {
            last = line.clone();
        }
        if line.is_empty() {
            take_frame!();
            if err.is_some() {
                break;
            }
        } else if let Some(rest) = line.strip_prefix("event:") {
            evname = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("data:") {
            let piece = rest.strip_prefix(' ').unwrap_or(rest);
            if !data_buf.is_empty() {
                data_buf.push('\n');
            }
            data_buf.push_str(piece);
        }
    }
    take_frame!();
    let _ = child.wait();
    if mid.is_empty() {
        // 粗兜底:从整行扫 message_id
        if let Some(p) = last.find("\"message_id\":") {
            let s: String = last[p + 13..].trim_start_matches('"').chars().take_while(|c| c.is_ascii_digit()).collect();
            if s.len() >= 10 {
                mid = s;
            }
        }
    }
    let conv = conv_of_body(body);
    let conv_out = if conv_srv.is_empty() { conv } else { conv_srv };
    let mut out = json!({
        "ok": err.is_none(),
        "message_id": mid,
        "conversation_id": conv_out,
        "chunks": chunks,
        "events": events,
        "bad_frames": bad_frames,
        "last_event": evname,
        "raw_tail": last_data,
        "text": texts.join("").chars().take(262_144).collect::<String>(),
        "total_ms": t0.elapsed().as_millis() as u64,
    });
    if let Some(e) = err {
        if let Some(o) = out.as_object_mut() {
            o.insert("err".into(), json!("STREAM_ERROR"));
            o.insert("error_code".into(), e.get("error_code").cloned().unwrap_or(Value::Null));
            o.insert("detail".into(), json!(e.get("extra").map(|x| x.to_string()).unwrap_or_default()));
            // 只有 error_code 判断不了原因，把错误帧原文一起带上（截断 2000 字）
            o.insert("err_raw".into(), json!(e.to_string().chars().take(2000).collect::<String>()));
        }
    }
    if let Some(o) = out.as_object_mut() {
        let code = code_of_last_line(&last);
        o.insert("http_code".into(), json!(code));
    }
    out
}

/// 会话列表:纯 HTTP,不碰浏览器。
/// `cursor` 传上一页返回的 `next_cursor`(就是最后一格的 conv_version,微秒串),
/// 不传 = 第一页(用当前时间当游标)。翻页时服务端会回一条游标自身那一格,这里按 conv_version 相等剔掉。
pub fn sessions(cursor: Option<&str>, timeout_s: u64, limit: usize, raw: bool) -> Value {
    let tab = uuid4();
    let qs = format!(
        "version_code=20800&language=zh&device_platform=web&doubao_device_platform=web&aid=497858\
&os=android&real_aid=497858&pkg_type=release_version&device_id=&pc_version=3.48.6\
&doubao_pc_version=3.48.6&web_id={tab}&tea_uuid={tab}&region=CN&sys_region=CN&samantha_web=1\
&web_platform=browser&use-olympus-account=1&web_tab_id={tab}"
    );
    let now_us = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros() as i64)
        .unwrap_or(0);
    let cur: Option<String> = cursor.map(|c| c.trim().to_string()).filter(|c| !c.is_empty());
    let cver: String = cur.clone().unwrap_or_else(|| now_us.to_string());
    // 带游标翻页时不能再要置顶:上游会把置顶重新插回头部,导致整页与上一页重叠、翻不到底
    let ptype: i32 = if cur.is_some() { 1 } else { 0 };
    let payload = json!({
        "cmd": 3200,
        "uplink_body": {"pull_recent_conv_chain_uplink_body": {
            "conv_version": cver, "limit": limit.min(50),
            "filter": {"conversation_type": [], "project_filter": 1},
            "message_count_per_conv": 0, "ext": {},
            "option": {"not_need_message": true, "need_complete_conversation": true, "need_coco_bot": false,
                       "need_pc_pin_chain": true, "pc_pin_query_type": ptype, "exclude_archive": true,
                       "only_archive": false},
            "api_version": 1, "direction": 1}},
        "sequence_id": uuid4(), "channel": 2, "version": "1"
    });
    let url = format!("https://www.doubao.com/im/chain/recent_conv?{qs}");
    let mut cmd = Command::new("curl");
    cmd.args(["--max-time", &timeout_s.to_string()]);
    cmd.args(curl_args(&url, &payload.to_string(), "application/json, text/plain, */*", &["agw-js-conv: str"]));
    // 会话列表把 SSE 头换成 JSON 头:先用 curl_args 的壳,再覆盖 Accept
    let out = match cmd.output() {
        Ok(o) => String::from_utf8_lossy(&o.stdout).to_string(),
        Err(e) => return json!({"ok": false, "err": e.to_string()}),
    };
    let body_txt = out.rsplit("\n__HTTP_CODE__:").nth(1).unwrap_or("").to_string();
    let json_txt: String = out.split("\n__HTTP_CODE__:").next().unwrap_or("").to_string();
    let code: u16 = body_txt.trim().parse().unwrap_or(0);
    let d: Value = match serde_json::from_str(json_txt.trim()) {
        Ok(v) => v,
        Err(_) => return json!({"ok": false, "err": format!("http {code}"), "raw": json_txt.chars().take(200).collect::<String>()}),
    };
    if raw {
        return json!({"ok": true, "raw": d});
    }
    let cells = d
        .get("downlink_body")
        .and_then(|x| x.get("pull_recent_conv_chain_downlink_body"))
        .and_then(|x| x.get("cells"))
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default();
    let mut list = Vec::new();
    let mut skipped_cursor = false;
    for c in cells {
        let cv = c.get("conversation").cloned().unwrap_or(json!({}));
        let cid = cv.get("conversation_id").map(|x| x.to_string().trim_matches('"').to_string()).unwrap_or_default();
        if cid.len() < 10 {
            continue;
        }
        // 翻页时第一格常是游标本身,剔掉避免重复
        if let Some(q) = &cur {
            let v = cv.get("conv_version").map(|x| x.to_string().trim_matches('"').to_string()).unwrap_or_default();
            if &v == q {
                skipped_cursor = true;
                continue;
            }
        }
        let t = cv.get("conversation_type").and_then(|x| x.as_i64()).unwrap_or(0);
        list.push(json!({
            "conversation_id": cid,
            "title": cv.get("name").and_then(|x| x.as_str()).unwrap_or(""),
            "type": if t == 3 { "task" } else if t == 0 || t == 1 || t == 2 { "chat" } else { "windows" },
            "conv_type": t,
            "pinned": cv.get("pinned_time").is_some(),
            "pinned_time": cv.get("pinned_time").cloned().unwrap_or(json!("")),
            "section": if cv.get("pinned_time").is_some() { "pinned-section" } else { "recent-section" }
        }));
    }
    if list.is_empty() {
        return json!({"ok": false, "err": "recent_conv 返回空列表", "http_code": code});
    }
    let dl = d.get("downlink_body").and_then(|x| x.get("pull_recent_conv_chain_downlink_body"));
    let has_more = dl.and_then(|x| x.get("has_more")).cloned().unwrap_or(json!(false));
    let next_cursor = dl
        .and_then(|x| x.get("next_conv_version"))
        .map(|x| x.as_str().map(|s| s.to_string()).unwrap_or_else(|| x.to_string().trim_matches('"').to_string()))
        .unwrap_or_default();
    let count = list.len();
    json!({
        "ok": true, "count": count, "sessions": list, "engine": "http",
        "has_more": has_more, "next_cursor": next_cursor, "skipped_cursor": skipped_cursor
    })
}

/// 会话历史：POST /im/chain/single（cmd 3100）。纯 cookie，不需要 a_bogus。
/// anchor_index 一律用字符串传（2^53-1 走 JSON number 会丢精度）；取最新一页传 9007199254740991。
/// direction 1 = 从锚点往前翻（更老）。
pub fn history(conv: &str, anchor: &str, direction: i64, limit: usize, timeout_s: u64, raw: bool) -> Value {
    let qs = "version_code=20800&language=zh&device_platform=web&doubao_device_platform=web&aid=497858\
&os=windows&real_aid=497858&pkg_type=release_version&device_id=7582495730435114502\
&pc_version=3.49.4&doubao_pc_version=3.49.4&region=CN&sys_region=CN&samantha_web=1\
&web_platform=browser&use-olympus-account=1";
    let payload = json!({
        "cmd": 3100,
        "uplink_body": {"pull_singe_chain_uplink_body": {
            "conversation_id": conv,
            "anchor_index": anchor,
            "conversation_type": 3,
            "direction": direction,
            "limit": limit.clamp(1, 50),
            "ext": {},
            "filter": {"index_list": []},
            "evaluate_ab_params": "",
            "evaluate_common_params": "",
            "option": {"lazy_load_strategy": 0}
        }},
        "sequence_id": uuid4(), "channel": 2, "version": "1"
    });
    let url = format!("https://www.doubao.com/im/chain/single?{qs}");
    let mut cmd = Command::new("curl");
    cmd.args(["--max-time", &timeout_s.to_string()]);
    cmd.args(curl_args(&url, &payload.to_string(), "application/json, text/plain, */*", &["agw-js-conv: str"]));
    let out = match cmd.output() {
        Ok(o) => String::from_utf8_lossy(&o.stdout).to_string(),
        Err(e) => return json!({"ok": false, "err": e.to_string()}),
    };
    let http_txt = out.rsplit("\n__HTTP_CODE__:").next().unwrap_or("").to_string();
    let json_txt: String = out.split("\n__HTTP_CODE__:").next().unwrap_or("").to_string();
    let code: u16 = http_txt.trim().parse().unwrap_or(0);
    let d: Value = match serde_json::from_str(json_txt.trim()) {
        Ok(v) => v,
        Err(_) => return json!({"ok": false, "err": format!("http {code}"), "raw": json_txt.chars().take(200).collect::<String>()}),
    };
    if raw {
        return json!({"ok": true, "raw": d});
    }
    let st = d.get("status_code").and_then(|x| x.as_i64()).unwrap_or(0);
    if st != 0 {
        return json!({"ok": false, "err": d.get("status_desc").and_then(|x| x.as_str()).unwrap_or("upstream error"),
                      "status_code": st, "http_code": code});
    }
    let dl = d.get("downlink_body").and_then(|x| x.get("pull_singe_chain_downlink_body")).cloned().unwrap_or(json!({}));
    let raw_msgs = dl.get("messages").and_then(|x| x.as_array()).cloned().unwrap_or_default();
    let mut list = Vec::new();
    for m in raw_msgs {
        let mut txt = String::new();
        if let Some(cb) = m.get("content_block") {
            collect_text(cb, &mut txt);
        }
        if txt.trim().is_empty() {
            if let Some(c) = m.get("content") {
                collect_text(c, &mut txt);
            }
        }
        let sender = m
            .get("sender_id")
            .map(|x| x.as_str().map(|s| s.to_string()).unwrap_or_else(|| x.to_string().trim_matches('"').to_string()))
            .unwrap_or_default();
        // role 以 user_type 为准（AI 恒 2、真人恒 1），BOT_ID 兜底：
        // 模型/模式切换后 AI 的 sender_id 会变（2026-11-26 起不再等于 BOT_ID），
        // 只认 BOT_ID 会把所有 AI 消息判成 user，界面全显示“你”。
        let ut = m.get("user_type").and_then(|x| x.as_i64()).unwrap_or(0);
        let role = if ut == 2 || sender == BOT_ID { "assistant" } else { "user" };
        // 是否已经生成完：上游把完成标记放在 ext.is_finish（"1"/true/数字都见过）
        let finished = m
            .get("ext")
            .and_then(|e| e.get("is_finish"))
            .map(|x| match x {
                Value::String(t) => t == "1" || t.eq_ignore_ascii_case("true"),
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_i64().map(|v| v != 0).unwrap_or(false),
                _ => false,
            })
            .unwrap_or(false);
        // 这一条消息里出现过的图（历史消息的正文是纯文本，图在 content_block 的结构里）
        let mut imgs: Vec<String> = Vec::new();
        if let Some(cb) = m.get("content_block") {
            walk_img(cb, &mut imgs);
        }
        if let Some(c) = m.get("content") {
            walk_img(c, &mut imgs);
        }
        dedupe_img_variants(&mut imgs);
        imgs.truncate(6);
        list.push(json!({
            "index": m.get("index_in_conv").cloned().unwrap_or(Value::Null),
            "message_id": m.get("message_id").cloned().unwrap_or(json!("")),
            "sender_id": sender,
            "role": role,
            "user_type": m.get("user_type").cloned().unwrap_or(json!(0)),
            "is_finish": finished,
            "status": m.get("status").cloned().unwrap_or(json!(0)),
            "content_status": m.get("content_status").cloned().unwrap_or(json!(0)),
            "create_time": m.get("create_time").cloned().unwrap_or(json!(0)),
            "text": txt.trim(),
            "img": imgs,
        }));
    }
    // 上游按锚点往前返回（新→旧），这里翻成正序，调用方可直接拼接
    let idx = |m: &Value| -> Option<i64> {
        match m.get("index") {
            Some(Value::Number(n)) => n.as_i64(),
            Some(Value::String(s)) => s.trim().parse::<i64>().ok(),
            _ => None,
        }
    };
    if list.iter().all(|m| idx(m).is_some()) {
        list.sort_by_key(|m| idx(m).unwrap_or(0));
    }
    // 会话是否还在生成：最后一条是 assistant 且未 finished
    let streaming = list
        .last()
        .map(|m| m.get("role").and_then(|r| r.as_str()) == Some("assistant")
            && m.get("is_finish").and_then(|f| f.as_bool()) != Some(true))
        .unwrap_or(false);

    json!({
        "ok": true, "count": list.len(), "streaming": streaming, "messages": list,
        "has_more": dl.get("has_more").cloned().unwrap_or(json!(false)),
        "next_index": dl.get("next_index").cloned().unwrap_or(Value::Null),
        "msg_cursor": dl.get("msg_cursor").cloned().unwrap_or(json!("")),
        "http_code": code, "engine": "http"
    })
}

fn collect_text(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            for (k, s) in m {
                if k == "text" {
                    if let Some(t) = s.as_str() {
                        if !t.is_empty() {
                            out.push_str(t);
                            out.push('\n');
                        }
                    }
                } else if k == "text_block" {
                    if let Some(t) = s.get("text").and_then(|x| x.as_str()) {
                        out.push_str(t);
                        out.push('\n');
                    }
                } else if s.is_object() || s.is_array() {
                    collect_text(s, out);
                }
            }
        }
        Value::Array(a) => {
            for x in a {
                collect_text(x, out);
            }
        }
        _ => {}
    }
}

/// 从一帧里收集 (block_type, block_id)：用于统计"思考段数 / 搜索次数"。
/// block_id 存在帧里（见 FULL_MSG_NOTIFY / patch_op），按 id 去重才不会把
/// 同一块的重复下发数成多次。
pub fn mark_blocks(
    data: &str,
    think: &mut std::collections::HashSet<String>,
    search: &mut std::collections::HashSet<String>,
) -> (u32, u32) {
    if let Ok(v) = serde_json::from_str::<Value>(data) {
        walk_pairs(&v, think, search);
    }
    (search.len() as u32, think.len() as u32)
}

fn walk_pairs(
    v: &Value,
    think: &mut std::collections::HashSet<String>,
    search: &mut std::collections::HashSet<String>,
) {
    match v {
        Value::Object(o) => {
            if let (Some(bt), Some(id)) = (
                o.get("block_type").and_then(|x| x.as_i64()),
                o.get("block_id").and_then(|x| x.as_str()),
            ) {
                match bt {
                    10091 => {
                        think.insert(id.to_string());
                    }
                    10025 => {
                        search.insert(id.to_string());
                    }
                    _ => {}
                }
            }
            for (_, x) in o {
                walk_pairs(x, think, search);
            }
        }
        Value::Array(a) => {
            for x in a {
                walk_pairs(x, think, search);
            }
        }
        _ => {}
    }
}


// ---------- 图片：从帧里挖内容图 URL ----------

/// 只放行内容图：图片站域名 + 图片后缀；UI 图标（tool_icon / thinking / bytednsdoc 静态资源）一律丢
pub fn img_url_ok(u: &str) -> bool {
    let l = u.to_ascii_lowercase();
    if !l.starts_with("http") {
        return false;
    }
    let ext_ok = l.contains(".jpeg") || l.contains(".jpg")
        || l.contains(".png") || l.contains(".webp") || l.contains(".gif");
    if !ext_ok {
        return false;
    }
    if l.contains("bytednsdoc.com") || l.contains("tool_icon") || l.contains("/icon")
        || l.contains("thinking") || l.contains("avatar") {
        return false;
    }
    l.contains("byteimg.com") || l.contains("doubao-search")
}

fn walk_img(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => {
            for tok in s.split(|c: char| {
                c == '"' || c == '\\' || c == ' ' || c == ')' || c == '(' || c == ',' || c == '\n'
            }) {
                if img_url_ok(tok) && !out.iter().any(|x| x == tok) {
                    out.push(tok.to_string());
                }
            }
        }
        Value::Array(a) => {
            for x in a {
                walk_img(x, out);
            }
        }
        Value::Object(o) => {
            for (_, x) in o {
                walk_img(x, out);
            }
        }
        _ => {}
    }
}

/// 同一张原图会被上游拆成多个渲染变体（~tplv-...-cgen / -image_raw / -cthumb，CDN 域名也不同），
/// 这里按 `~tplv-` 之前的部分归一，每组只留一个：image_raw > cgen > cthumb > 其他。
fn img_variant_key(u: &str) -> String {
    let base = match u.find("~tplv-") {
        Some(i) => &u[..i],
        None => u,
    };
    // CDN 分片域名（p3-/p6-/p26-flow-sign...）也算同一张图，key 只留 path
    let after_scheme = match base.find("://") {
        Some(i) => &base[i + 3..],
        None => base,
    };
    match after_scheme.find('/') {
        Some(j) => after_scheme[j..].to_string(),
        None => after_scheme.to_string(),
    }
}

fn img_variant_rank(u: &str) -> u8 {
    // cgen 是 web 端实际展示的那张（尺寸适中、带水印），raw 原图太大，cthumb 太小
    if u.contains("cgen") {
        0
    } else if u.contains("image_raw") {
        1
    } else if u.contains("cthumb") {
        2
    } else {
        3
    }
}

fn dedupe_img_variants(v: &mut Vec<String>) {
    let mut order: Vec<String> = Vec::new();
    let mut best: std::collections::HashMap<String, (u8, String)> = std::collections::HashMap::new();
    for u in v.iter() {
        let k = img_variant_key(u);
        if !order.iter().any(|x| x == &k) {
            order.push(k.clone());
        }
        let r = img_variant_rank(u);
        match best.get(&k) {
            Some((br, _)) if *br <= r => {}
            _ => {
                best.insert(k, (r, u.clone()));
            }
        }
    }
    v.clear();
    for k in order {
        if let Some((_, u)) = best.get(&k) {
            v.push(u.clone());
        }
    }
}

/// 一帧里出现的所有内容图（去重、保序）
pub fn images_in(data: &str) -> Vec<String> {
    let v: Value = match serde_json::from_str(data) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    walk_img(&v, &mut out);
    dedupe_img_variants(&mut out);
    out
}
