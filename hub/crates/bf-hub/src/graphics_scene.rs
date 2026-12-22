//! Описание 3D-сцены для Blender: проверка JSON и сценарий bpy. Python: hub_graphics.py (`obj`, `number`,
//! `integer`, `vector`, `label`, `scene_json`, `bpy_script`, `game_processes`, `render_budget`).
//!
//! Данные модели попадают в сценарий только строковым литералом Python (`json.loads('…')`): JSON в ASCII, в
//! литерале экранированы обратная косая и апостроф — как `repr()` у Python. Исполняемым фрагментом они не
//! становятся никогда.

use std::path::Path;

use serde_json::{json, Map, Value};

use crate::graphics::gerr;
use crate::maps::Res;

/// `obj(value, keys)`: словарь без лишних полей.
fn obj<'a>(value: &'a Value, keys: &[&str]) -> Res<&'a Map<String, Value>> {
    match value.as_object() {
        Some(m) if m.keys().all(|k| keys.contains(&k.as_str())) => Ok(m),
        _ => Err(gerr(
            "Неверные поля описания. Используйте схему из describe",
        )),
    }
}

/// `number(value, low, high)`: int или float (не bool), конечное, в пределах.
fn number(value: &Value, low: f64, high: f64) -> Res<Value> {
    match value.as_f64() {
        Some(v) if value.is_number() && v.is_finite() && low <= v && v <= high => Ok(value.clone()),
        _ => Err(gerr("Число выходит за допустимые пределы")),
    }
}

/// `integer(value, low, high)`: строго int.
fn integer(value: &Value, low: i64, high: i64) -> Res<Value> {
    let v = match value {
        Value::Number(n) if n.is_i64() || n.is_u64() => n.as_i64(),
        _ => None,
    };
    match v {
        Some(v) if low <= v && v <= high => Ok(value.clone()),
        _ => Err(gerr(format!("Нужно целое число от {low} до {high}"))),
    }
}

/// `vector(value, size, low, high)`.
fn vector(value: &Value, size: usize, low: f64, high: f64) -> Res<Value> {
    let Some(a) = value.as_array().filter(|a| a.len() == size) else {
        return Err(gerr(format!("Укажите список из {size} чисел")));
    };
    Ok(Value::Array(
        a.iter().map(|v| number(v, low, high)).collect::<Res<_>>()?,
    ))
}

/// `label(value)`.
fn label(value: &Value) -> Res<Value> {
    match value.as_str() {
        Some(s) if s.chars().count() <= 200 && !s.chars().any(|c| (c as u32) < 32) => {
            Ok(value.clone())
        }
        _ => Err(gerr(
            "Название: до 200 букв и знаков без управляющих символов",
        )),
    }
}

fn get<'a>(m: &'a Map<String, Value>, key: &str, default: &'a Value) -> &'a Value {
    m.get(key).unwrap_or(default)
}

fn one_of(v: &Value, allowed: &[&str]) -> bool {
    v.as_str().is_some_and(|s| allowed.contains(&s))
}

fn same_numbers(a: &Value, b: &Value) -> bool {
    match (a.as_array(), b.as_array()) {
        (Some(x), Some(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| p.as_f64() == q.as_f64())
        }
        _ => false,
    }
}

/// `scene_json(scene)`: проверенная сцена с подставленными значениями по умолчанию; порядок ключей — как у Python.
pub fn scene_json(scene: &Value) -> Res<Value> {
    let s = obj(
        scene,
        &[
            "objects",
            "lights",
            "camera",
            "width",
            "height",
            "engine",
            "samples",
            "device",
            "seconds",
            "save_blend",
        ],
    )?;
    let (d_engine, d_device) = (json!("EEVEE"), json!("CPU"));
    let (engine, device) = (get(s, "engine", &d_engine), get(s, "device", &d_device));
    if !one_of(engine, &["EEVEE", "Cycles"]) || !one_of(device, &["CPU", "GPU"]) {
        return Err(gerr("Движок: EEVEE или Cycles; устройство: CPU или GPU"));
    }
    let mut result = Map::new();
    result.insert(
        "width".into(),
        integer(get(s, "width", &json!(1280)), 16, 3840)?,
    );
    result.insert(
        "height".into(),
        integer(get(s, "height", &json!(720)), 16, 2160)?,
    );
    result.insert(
        "samples".into(),
        integer(get(s, "samples", &json!(32)), 1, 256)?,
    );
    result.insert(
        "seconds".into(),
        integer(get(s, "seconds", &json!(120)), 1, 600)?,
    );
    result.insert("engine".into(), engine.clone());
    result.insert("device".into(), device.clone());
    let save_blend = get(s, "save_blend", &Value::Bool(false));
    if !save_blend.is_boolean() {
        return Err(gerr("Сохранение .blend задаётся значением true или false"));
    }
    result.insert("save_blend".into(), save_blend.clone());
    let empty = json!([]);
    let objects = get(s, "objects", &empty);
    let Some(objects) = objects.as_array().filter(|a| (1..=100).contains(&a.len())) else {
        return Err(gerr("В сцене нужно от 1 до 100 примитивов"));
    };
    let mut out = vec![];
    for item in objects {
        let m = obj(
            item,
            &[
                "type",
                "name",
                "location",
                "rotation",
                "scale",
                "color",
                "roughness",
                "metallic",
            ],
        )?;
        let d_kind = json!("cube");
        let kind = get(m, "type", &d_kind);
        if !one_of(
            kind,
            &["cube", "sphere", "cylinder", "cone", "plane", "torus"],
        ) {
            return Err(gerr(
                "Примитив: cube, sphere, cylinder, cone, plane или torus",
            ));
        }
        out.push(json!({
            "type": kind,
            "name": label(get(m, "name", &json!("Объект")))?,
            "location": vector(get(m, "location", &json!([0, 0, 0])), 3, -10000.0, 10000.0)?,
            "rotation": vector(get(m, "rotation", &json!([0, 0, 0])), 3, -360.0, 360.0)?,
            "scale": vector(get(m, "scale", &json!([1, 1, 1])), 3, 0.001, 1000.0)?,
            "color": vector(get(m, "color", &json!([0.3, 0.6, 0.8, 1])), 4, 0.0, 1.0)?,
            "roughness": number(get(m, "roughness", &json!(0.5)), 0.0, 1.0)?,
            "metallic": number(get(m, "metallic", &json!(0)), 0.0, 1.0)?,
        }));
    }
    result.insert("objects".into(), Value::Array(out));
    let d_lights = json!([{"type": "AREA", "location": [4, -4, 6], "energy": 1000}]);
    let lights = get(s, "lights", &d_lights);
    let Some(lights) = lights.as_array().filter(|a| a.len() <= 8) else {
        return Err(gerr("Разрешено до восьми источников света"));
    };
    let mut out = vec![];
    for light in lights {
        let m = obj(light, &["type", "location", "energy", "color"])?;
        let d_kind = json!("AREA");
        let kind = get(m, "type", &d_kind);
        if !one_of(kind, &["AREA", "POINT", "SUN"]) {
            return Err(gerr("Свет: AREA, POINT или SUN"));
        }
        out.push(json!({
            "type": kind,
            "location": vector(get(m, "location", &json!([4, -4, 6])), 3, -10000.0, 10000.0)?,
            "energy": number(get(m, "energy", &json!(1000)), 0.0, 100000.0)?,
            "color": vector(get(m, "color", &json!([1, 1, 1])), 3, 0.0, 1.0)?,
        }));
    }
    result.insert("lights".into(), Value::Array(out));
    let d_cam = json!({});
    let cam = obj(get(s, "camera", &d_cam), &["location", "target", "lens"])?;
    let location = vector(
        get(cam, "location", &json!([6, -8, 6])),
        3,
        -10000.0,
        10000.0,
    )?;
    let target = vector(get(cam, "target", &json!([0, 0, 0])), 3, -10000.0, 10000.0)?;
    let lens = number(get(cam, "lens", &json!(50)), 10.0, 200.0)?;
    if same_numbers(&location, &target) {
        return Err(gerr(
            "Камера и точка, на которую она смотрит, должны различаться",
        ));
    }
    result.insert(
        "camera".into(),
        json!({"location": location, "target": target, "lens": lens}),
    );
    Ok(Value::Object(result))
}

/// `json.dumps(value, ensure_ascii=True)`: всё вне ASCII — `\uXXXX` (суррогатные пары для знаков выше U+FFFF).
pub fn dumps_ascii(v: &Value) -> String {
    let text = crate::util::dumps(v);
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            let mut buf = [0u16; 2];
            for unit in c.encode_utf16(&mut buf) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}

/// `repr(str)` для строки ASCII, в которой есть двойная кавычка (текст JSON-объекта): одинарные кавычки снаружи,
/// обратная косая и апостроф экранированы, непечатные знаки (в JSON остаётся только DEL) — `\xNN`.
fn py_repr_ascii(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\'' => out.push_str("\\'"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c == '\x7f' => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('\'');
    out
}

const BPY_BODY: &str = r#"
bpy.ops.object.select_all(action='SELECT')
bpy.ops.object.delete(use_global=False)
ops = {'cube': bpy.ops.mesh.primitive_cube_add, 'sphere': bpy.ops.mesh.primitive_uv_sphere_add,
       'cylinder': bpy.ops.mesh.primitive_cylinder_add, 'cone': bpy.ops.mesh.primitive_cone_add,
       'plane': bpy.ops.mesh.primitive_plane_add, 'torus': bpy.ops.mesh.primitive_torus_add}
for item in S['objects']:
    ops[item['type']](location=item['location'])
    ob = bpy.context.object
    ob.name = item['name']
    ob.scale = item['scale']
    ob.rotation_euler = [math.radians(v) for v in item['rotation']]
    mat = bpy.data.materials.new('Цвет')
    mat.diffuse_color = item['color']
    mat.use_nodes = True
    bsdf = mat.node_tree.nodes.get('Principled BSDF')
    bsdf.inputs['Base Color'].default_value = item['color']
    bsdf.inputs['Roughness'].default_value = item['roughness']
    bsdf.inputs['Metallic'].default_value = item['metallic']
    ob.data.materials.append(mat)
for item in S['lights']:
    light = bpy.data.lights.new('Свет', item['type'])
    light.energy, light.color = item['energy'], item['color']
    ob = bpy.data.objects.new('Свет', light)
    bpy.context.collection.objects.link(ob)
    ob.location = item['location']
    ob.rotation_euler = (Vector((0,0,0)) - ob.location).to_track_quat('-Z','Y').to_euler()
cam = bpy.data.objects.new('Камера', bpy.data.cameras.new('Камера'))
bpy.context.collection.objects.link(cam)
cam.location = S['camera']['location']
cam.rotation_euler = (Vector(S['camera']['target'])-cam.location).to_track_quat('-Z','Y').to_euler()
cam.data.lens = S['camera']['lens']
sc = bpy.context.scene
sc.camera = cam
sc.render.engine = 'CYCLES' if S['engine'] == 'Cycles' else 'BLENDER_EEVEE'
if S['engine'] == 'Cycles':
    sc.cycles.samples = S['samples']
    sc.cycles.device = S['device']
    if S['device'] == 'GPU':
        prefs = bpy.context.preferences.addons['cycles'].preferences
        prefs.compute_device_type = 'CUDA'
        prefs.get_devices()
        devices = [d for d in prefs.devices if d.type == 'CUDA']
        if not devices:
            raise RuntimeError('Нет доступного устройства CUDA')
        for d in prefs.devices:
            d.use = d.type == 'CUDA'
else:
    sc.eevee.taa_render_samples = S['samples']
sc.render.resolution_x, sc.render.resolution_y = S['width'], S['height']
sc.render.resolution_percentage = 100
sc.render.image_settings.file_format = 'PNG'
sc.render.filepath = S['output'] + '/render.png'
sc.render.threads_mode = 'FIXED'
sc.render.threads = 4
if S['save_blend']:
    bpy.ops.wm.save_as_mainfile(filepath=S['output'] + '/scene.blend')
bpy.ops.render.render(write_still=True)
"#;

/// Путь для сценария как `str(Path(output).resolve())`: без префикса `\\?\` расширенной длины.
pub fn plain_path(p: &Path) -> String {
    let s = crate::maps::resolve(p).to_string_lossy().into_owned();
    match s.strip_prefix(r"\\?\UNC\") {
        Some(rest) => format!(r"\\{rest}"),
        None => s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s),
    }
}

/// `bpy_script(scene, output)`: сценарий Blender; путь результата выдаёт хаб, не модель.
pub fn bpy_script(scene: &Value, output: &Path) -> Res<String> {
    let mut data = scene_json(scene)?;
    data["output"] = json!(plain_path(output));
    Ok(format!(
        "import bpy, json, math\nfrom mathutils import Vector\nS = json.loads({})\n{BPY_BODY}",
        py_repr_ascii(&dumps_ascii(&data))
    ))
}

const GAMES: [&str; 17] = [
    "arma3",
    "arma3_x64",
    "arma3server",
    "arma3server_x64",
    "arma3battleye",
    "cyberpunk2077",
    "bf3",
    "bf4",
    "bf2042",
    "bf6",
    "escapefromtarkov",
    "deltaforceclient-win64-shipping",
    "arenabreakoutinfinite",
    "cs2",
    "dota2",
    "hl2",
    "gmod",
];

/// `Path(name).stem.lower()` для имени файла процесса.
fn stem_lower(name: &str) -> String {
    let name = name.to_lowercase();
    match name.rfind('.') {
        Some(i) if i > 0 && i < name.len() - 1 => name[..i].to_string(),
        _ => name,
    }
}

/// Игра ли процесс с таким именем (Windows — имя файла без расширения, Linux — comm целиком).
pub fn is_game(name: &str) -> bool {
    if cfg!(windows) {
        GAMES.contains(&stem_lower(name).as_str())
    } else {
        GAMES.contains(&name.trim().to_lowercase().as_str())
    }
}

/// `game_processes()`: чтение имён, без управления чужими процессами. Сбой датчика закрывает GPU-запуск.
pub fn game_processes() -> Res<Vec<String>> {
    match crate::procs::process_names() {
        Some(names) => Ok(names.into_iter().filter(|n| is_game(n)).collect()),
        None => Err(gerr(
            "Не удалось проверить запущенные игры. GPU-рендер отложен",
        )),
    }
}

/// Вторая половина `render_budget(scene)` — проверки GPU по снимку бюджета и списку игр (память уже проверена
/// `hub_budget.ensure`).
pub fn gpu_check(scene: &Value, snap: &Value, games: impl FnOnce() -> Res<Vec<String>>) -> Res<()> {
    let gpu = scene["engine"] == "EEVEE" || scene["device"] == "GPU";
    if !gpu {
        return Ok(());
    }
    if snap["mode"] == "game"
        || crate::util::truthy(snap.get("arma_running"))
        || !games()?.is_empty()
    {
        return Err(gerr(
            "Запущена игра или включён режим «Игра». Закройте игру и выберите «Работа» перед GPU-рендером",
        ));
    }
    let free = snap["gpus"].as_array().filter(|a| !a.is_empty()).map(|a| {
        a.iter()
            .map(|g| g.get("free").and_then(Value::as_f64).unwrap_or(0.0))
            .fold(f64::MIN, f64::max)
    });
    if free.is_none_or(|f| f < 4.0 * 1024.0 * 1024.0 * 1024.0) {
        return Err(gerr(
            "Для GPU-рендера нужно 4 ГБ свободной видеопамяти сверх занятой нейросетью. Выберите Cycles и CPU",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scene(extra: Value) -> Value {
        let mut s = json!({"objects": [{"type": "cube", "name": "Куб"}]});
        for (k, v) in extra.as_object().unwrap() {
            s[k.as_str()] = v.clone();
        }
        s
    }

    /// tests/test_hub_graphics.py::test_scene_limits
    #[test]
    fn scene_limits() {
        let hundred_one: Vec<Value> = (0..101).map(|_| json!({})).collect();
        let bad = [
            scene(json!({"width": 3841})),
            scene(json!({"height": 2161})),
            scene(json!({"samples": 257})),
            scene(json!({"seconds": 601})),
            scene(json!({"samples": true})),
            scene(json!({"width": 1280.5})),
            scene(json!({"engine": "__import__"})),
            scene(json!({"device": "X"})),
            scene(json!({"save_blend": "true"})),
            json!({"objects": [{"type": "__import__"}]}),
            json!({"objects": [{"location": [true, 1, 1]}]}),
            json!({"objects": [{"scale": [0, 1, 1]}]}),
            json!({"objects": [{"name": "a\nb"}]}),
            json!({"objects": []}),
            json!({"objects": hundred_one}),
            scene(json!({"python": "print(1)"})),
            scene(json!({"camera": {"location": [0, 0, 0], "target": [0, 0, 0]}})),
            Value::Null,
            json!([]),
        ];
        for b in bad {
            assert!(scene_json(&b).is_err(), "{b}");
        }
        let ok = scene_json(&scene(json!({}))).unwrap();
        let keys: Vec<&str> = ok.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            [
                "width",
                "height",
                "samples",
                "seconds",
                "engine",
                "device",
                "save_blend",
                "objects",
                "lights",
                "camera"
            ]
        );
        assert_eq!(ok["objects"][0]["color"], json!([0.3, 0.6, 0.8, 1]));
        assert_eq!(ok["lights"][0]["energy"], 1000);
        assert_eq!(ok["camera"]["lens"], 50);
    }

    /// tests/test_hub_graphics.py::test_script_data_is_a_literal_no_injection
    #[test]
    fn script_data_is_a_literal() {
        let attack = "Куб'); __import__('os').system('boom'); #";
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("path'injection");
        let script = bpy_script(&json!({"objects": [{"name": attack}]}), &out).unwrap();
        let line = script
            .lines()
            .find(|l| l.starts_with("S = json.loads("))
            .unwrap();
        let literal = line
            .strip_prefix("S = json.loads('")
            .unwrap()
            .strip_suffix("')")
            .unwrap();
        // внутри литерала нет незаэкранированного апострофа: он не может закончиться раньше времени
        let mut prev_backslashes = 0;
        for c in literal.chars() {
            if c == '\'' {
                assert_eq!(prev_backslashes % 2, 1, "незаэкранированный апостроф");
            }
            prev_backslashes = if c == '\\' { prev_backslashes + 1 } else { 0 };
        }
        assert!(literal.is_ascii());
        // обратное преобразование литерала Python даёт исходные данные
        let mut json_text = String::new();
        let mut it = literal.chars();
        while let Some(c) = it.next() {
            if c == '\\' {
                json_text.push(it.next().unwrap());
            } else {
                json_text.push(c);
            }
        }
        let data: Value = serde_json::from_str(&json_text).unwrap();
        assert_eq!(data["objects"][0]["name"], attack);
        assert_eq!(data["output"], plain_path(&out));
        assert!(
            script.contains("bpy.ops.wm.save_as_mainfile") && !script.contains("--python-expr")
        );
        assert!(!script.contains("exec(") && !script.contains("eval("));
    }

    #[test]
    fn ascii_dump_like_python() {
        assert_eq!(
            dumps_ascii(&json!({"a": "Куб 😀", "b": [1, 0.5]})),
            "{\"a\": \"\\u041a\\u0443\\u0431 \\ud83d\\ude00\", \"b\": [1, 0.5]}"
        );
    }

    /// tests/test_hub_graphics.py::test_gpu_game_vram_and_budget_refuse (часть про GPU)
    #[test]
    fn gpu_refusals() {
        let s = scene_json(&scene(json!({}))).unwrap();
        let work = json!({"mode": "work", "gpus": [{"free": 8u64 * 1024 * 1024 * 1024}]});
        assert!(gpu_check(&s, &work, || Ok(vec![])).is_ok());
        let e = gpu_check(&s, &work, || Ok(vec!["arma3_x64.exe".into()])).unwrap_err();
        assert!(e.msg.contains("игр"));
        let e = gpu_check(&s, &json!({"mode": "game", "gpus": []}), || Ok(vec![])).unwrap_err();
        assert!(e.msg.contains("Игра"));
        let e = gpu_check(&s, &json!({"mode": "work", "gpus": [{"free": 1}]}), || {
            Ok(vec![])
        })
        .unwrap_err();
        assert!(e.msg.contains("видеопамяти"));
        assert!(gpu_check(&s, &json!({"mode": "work", "gpus": []}), || Ok(vec![])).is_err());
        // Cycles на CPU видеопамять не проверяет и игры не опрашивает
        let cpu = scene_json(&scene(json!({"engine": "Cycles"}))).unwrap();
        assert!(gpu_check(&cpu, &json!({"mode": "work", "gpus": []}), || panic!()).is_ok());
        assert!(is_game(if cfg!(windows) {
            "Arma3_x64.exe"
        } else {
            "arma3_x64"
        }));
        assert!(!is_game("explorer.exe"));
    }
}
