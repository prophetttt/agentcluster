// Read only the declarative subset. Never evaluate uploaded Nix or open host paths.
use rnix::ast::{self, Expr, HasEntry, InterpolPart};
use serde_json::{Map, Value};

type Result<T> = std::result::Result<T, String>;

pub fn parse(source: &str) -> Result<Value> {
    let parsed = rnix::Root::parse(source);
    if let Some(problem) = parsed.errors().first() {
        return Err(format!("Nix 语法错误：{problem}"));
    }
    let Some(Expr::Lambda(module)) = parsed.tree().expr() else {
        return Err("请使用 { pkgs, ... }: { ... } 格式".into());
    };
    let Some(ast::Param::Pattern(pattern)) = module.param() else {
        return Err("缺少 pkgs 参数".into());
    };
    let args: Vec<_> = pattern.pat_entries().collect();
    if args.len() != 1 || args[0].to_string() != "pkgs" || pattern.pat_bind().is_some() {
        return Err("只允许 pkgs 参数".into());
    }
    read(module.body().ok_or("缺少 Agent 定义")?, "", 0)
}

fn is_package_field(field: &str) -> bool {
    matches!(field, "engine.package" | "software")
        || field
            .strip_prefix("listeners.")
            .and_then(|s| s.strip_suffix(".package"))
            .is_some_and(|k| !k.is_empty() && !k.contains('.'))
}

fn insert_nested(
    map: &mut Map<String, Value>,
    segments: &[String],
    val: Value,
    full_path: &str,
) -> Result<()> {
    let [first, rest @ ..] = segments else {
        return Err("缺少字段名".into());
    };
    if rest.is_empty() {
        match (map.get_mut(first), val) {
            (Some(Value::Object(existing)), Value::Object(incoming)) => {
                for (k, v) in incoming {
                    let child = format!("{full_path}.{k}");
                    insert_nested(existing, &[k], v, &child)?;
                }
                Ok(())
            }
            (Some(_), _) => Err(format!("字段重复：{full_path}")),
            (None, v) => {
                map.insert(first.clone(), v);
                Ok(())
            }
        }
    } else {
        let entry = map
            .entry(first.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        let Value::Object(sub) = entry else {
            return Err(format!("字段重复：{full_path}"));
        };
        insert_nested(sub, rest, val, full_path)
    }
}

fn read(expr: Expr, field: &str, depth: usize) -> Result<Value> {
    if depth > 24 {
        return Err("声明嵌套过深".into());
    }
    let nested = |e| read(e, field, depth + 1);
    match expr {
        Expr::AttrSet(set) if set.rec_token().is_none() && set.inherits().next().is_none() => {
            let mut map = Map::new();
            for item in set.attrpath_values() {
                let path = item.attrpath().ok_or("缺少字段名")?;
                let mut segments = Vec::new();
                for attr in path.attrs() {
                    let ast::Attr::Ident(name) = attr else {
                        return Err("请使用固定字段名".into());
                    };
                    segments.push(name.to_string());
                }
                if segments.is_empty() || segments.len() > 4 {
                    return Err(format!("请把 {path} 写成嵌套属性集"));
                }
                let joined = segments.join(".");
                let child = if field.is_empty() {
                    joined
                } else {
                    format!("{field}.{joined}")
                };
                let val = read(
                    item.value().ok_or("缺少字段值")?,
                    &child,
                    depth + segments.len(),
                )?;
                insert_nested(&mut map, &segments, val, &child)?;
            }
            Ok(Value::Object(map))
        }
        Expr::List(list) => list
            .items()
            .map(nested)
            .collect::<Result<_>>()
            .map(Value::Array),
        Expr::Str(_)
            if is_package_field(field)
                || matches!(field, "engine.instructions" | "skills.source") =>
        {
            Err(format!(
                "{field} 需要 pkgs 软件包或包内相对路径，不能使用字符串"
            ))
        }
        Expr::Str(s) => {
            let mut value = String::new();
            for part in s.normalized_parts() {
                let InterpolPart::Literal(text) = part else {
                    return Err(format!("{field} 不支持字符串插值"));
                };
                value.push_str(&text);
            }
            Ok(Value::String(value))
        }
        Expr::Literal(n) => {
            serde_json::from_str(&n.to_string()).map_err(|_| format!("{field} 数字无效"))
        }
        Expr::Ident(i) if matches!(i.to_string().as_str(), "true" | "false" | "null") => {
            serde_json::from_str(&i.to_string()).map_err(|e| e.to_string())
        }
        Expr::Path(p)
            if matches!(field, "engine.instructions" | "skills.source")
                || field.starts_with("lifecycle.") =>
        {
            let path = p.to_string();
            if !path.starts_with("./") || path.contains('$') {
                return Err(format!("{field} 需要包内相对路径"));
            }
            Ok(Value::String(path))
        }
        Expr::Select(sel)
            if is_package_field(field)
                && sel.default_expr().is_none()
                && sel.expr().is_some_and(|e| e.to_string() == "pkgs") =>
        {
            let name = sel.attrpath().ok_or("缺少软件名")?.to_string();
            Ok(Value::String(name))
        }
        Expr::With(w)
            if field == "software" && w.namespace().is_some_and(|e| e.to_string() == "pkgs") =>
        {
            let Some(Expr::List(list)) = w.body() else {
                return Err("software 必须为软件列表".into());
            };
            list.items()
                .map(|item| match item {
                    Expr::Ident(name) => Ok(Value::String(name.to_string())),
                    _ => Err("with pkgs 列表中只允许软件名".into()),
                })
                .collect::<Result<_>>()
                .map(Value::Array)
        }
        _ => Err(format!("字段 {field} 使用了不支持的 Nix 表达式")),
    }
}
