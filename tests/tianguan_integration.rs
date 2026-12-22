use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use indoc::indoc;
use serde_json::Value;

struct TempRepo(tempfile::TempDir);

impl TempRepo {
    fn new(name: &str) -> Self {
        let dir = tempfile::Builder::new()
            .prefix(&format!("dm_index_it_{name}_"))
            .tempdir()
            .expect("create temp repo");
        Self(dir)
    }

    fn path(&self) -> &Path {
        self.0.path()
    }

    fn db_path(&self) -> PathBuf {
        self.0.path().join(".dm-index.sqlite")
    }

    fn write_file(&self, rel: &str, content: &str) {
        let full = self.0.path().join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(full, content).unwrap();
    }

    fn write_dme(&self, name: &str, includes: &[&str]) {
        let mut content = String::new();
        for rel in includes {
            content.push_str(&format!("#include \"{}\"\n", rel.replace('/', "\\")));
        }
        self.write_file(name, &content);
    }

    fn run_git(&self, args: &[&str]) {
        let output = Command::new("git")
            .arg("-C")
            .arg(self.0.path())
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .expect("git available");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

fn dm_index_cmd(root: &Path, db: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_dm-index"));
    cmd.arg("--root").arg(root).arg("--db").arg(db);
    cmd
}

fn run_cmd(cmd: &mut Command) -> Output {
    cmd.output().expect("failed to execute dm-index binary")
}

fn run_ok(cmd: &mut Command) -> String {
    let output = run_cmd(cmd);
    assert!(
        output.status.success(),
        "dm-index failed ({:?}):\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("stdout must be UTF-8")
}

fn run_json(cmd: &mut Command) -> Value {
    let out = run_ok(cmd);
    assert!(
        out.ends_with('\n'),
        "JSON output missing trailing newline: {out:?}"
    );
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("invalid JSON ({e}):\n{out}"))
}

#[test]
fn tianguan_modular_override_chain_type_and_proc_slicing() {
    let repo = TempRepo::new("modular_chain");
    let defines = "code/__DEFINES/reagents.dm";
    let base_reagents = "code/modules/reagents/chemistry/reagents.dm";
    let medicine = "code/modules/reagents/chemistry/reagents/medicine_reagents.dm";
    let skyrat =
        "modular_skyrat/master_files/code/modules/reagents/medicine_reagents/medicine_reagents.dm";
    let zh = "modular_zh/modules/i18n/reagents_override.dm";
    let zubbers = "modular_zubbers/code/modules/reagents/medicine_override.dm";

    repo.write_file(
        defines,
        indoc! {r#"
            #define REAGENTS_METABOLISM 0.2
            #define REAGENTS_EFFECT_MULTIPLIER 2.5
            #define REM REAGENTS_EFFECT_MULTIPLIER
            #define REAGENT_ORGANIC 1
            #define REAGENT_SYNTHETIC 2
            #define LANG(key, txt) txt
            #define span_warning(t) "[t]"
        "#},
    );
    repo.write_file(
        base_reagents,
        indoc! {r#"
            /proc/to_chat(target, message)
                return
            /datum/reagent
                var/metabolization_rate = REAGENTS_METABOLISM * REM
                var/overdose_threshold = 0
                var/process_flags = REAGENT_ORGANIC
            /datum/reagent/proc/on_mob_life(mob/M)
                // base reagent tick
                return 1
            /datum/reagent/proc/expose_mob(mob/M)
                return 0
        "#},
    );
    repo.write_file(
        medicine,
        indoc! {r#"
            /datum/reagent/medicine
                var/is_medicine = TRUE
            /datum/reagent/medicine/rezadone
                metabolization_rate = 0.5 * REM
                overdose_threshold = 30
            /datum/reagent/medicine/rezadone/on_mob_life(mob/M)
                . = ..()
                return 2
            /datum/reagent/medicine/granibitaluri
                overdose_threshold = 20
        "#},
    );
    repo.write_file(
        skyrat,
        indoc! {r#"
            /datum/reagent/medicine/rezadone
                process_flags = REAGENT_ORGANIC | REAGENT_SYNTHETIC
            /datum/reagent/medicine/rezadone/expose_mob(mob/M)
                . = ..()
                return 1
        "#},
    );
    repo.write_file(
        zh,
        indoc! {r#"
            /datum/reagent/medicine/rezadone/on_mob_life(mob/M)
                // zh i18n comment
                . = ..()
                to_chat(M, span_warning(LANG("datum.1a2b3c", null)))
                to_chat(M, LANG("datum.4d5e6f", list(M)))
                var/doc = {"sample
            LANG("datum.ignored", null)
            "}
                return doc ? 3 : 0
        "#},
    );
    repo.write_file(
        zubbers,
        indoc! {r#"
            /datum/reagent/medicine/rezadone
                overdose_threshold = 45
            /datum/reagent/medicine/rezadone/on_mob_life(mob/M)
                . = ..()
                return REM
        "#},
    );
    repo.write_dme(
        "tgstation.dme",
        &[defines, base_reagents, medicine, skyrat, zh, zubbers],
    );

    let db = repo.db_path();

    // First query auto-builds index and inspects merged vars + override chain.
    let ty = run_json(
        dm_index_cmd(repo.path(), &db)
            .args(["--dme", "tgstation.dme", "--json"])
            .args(["type", "rezadone", "--inherited"]),
    );
    let item = &ty["items"][0];
    assert_eq!(item["path"], "/datum/reagent/medicine/rezadone");

    let vars = item["vars"].as_array().expect("vars array");
    let var_val = |name: &str| {
        vars.iter()
            .find(|v| v["name"] == name)
            .unwrap_or_else(|| panic!("missing var {name} in {vars:?}"))
    };
    assert_eq!(var_val("metabolization_rate")["const_value"], "1.25");
    assert_eq!(var_val("overdose_threshold")["const_value"], "45");
    assert_eq!(var_val("process_flags")["const_value"], "3");
    assert_eq!(var_val("is_medicine")["const_value"], "1");

    let ov_files: Vec<&str> = item["override_files"]
        .as_array()
        .expect("override_files array")
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    for expected in [medicine, skyrat, zh, zubbers] {
        assert!(
            ov_files.contains(&expected),
            "missing override file {expected} in {ov_files:?}"
        );
    }

    // Sliced proc with --with-parents and --fold-macro LANG.
    let sliced = run_ok(
        dm_index_cmd(repo.path(), &db)
            .args(["--dme", "tgstation.dme", "--fold-macro", "LANG"])
            .args([
                "proc",
                "on_mob_life",
                "--owner",
                "rezadone",
                "--code",
                "--with-parents",
            ]),
    );
    let i_zubbers = sliced.find(zubbers).expect("missing zubbers override");
    let i_zh = sliced.find(zh).expect("missing zh override");
    let i_medicine = sliced.find(medicine).expect("missing medicine impl");
    let i_base = sliced
        .find(base_reagents)
        .expect("missing base reagent impl");
    assert!(
        i_zubbers < i_zh && i_zh < i_medicine && i_medicine < i_base,
        "unexpected override/parent order:\n{sliced}"
    );
    assert!(!sliced.contains("zh i18n comment"));
    assert!(!sliced.contains("base reagent tick"));
    assert!(sliced.contains("LANG(...)"));
    assert!(!sliced.contains("datum.1a2b3c"));
    assert!(sliced.contains("LANG(list(M))"));
    assert!(!sliced.contains("datum.4d5e6f"));
    assert!(
        sliced.contains("LANG(\"datum.ignored\", null)"),
        "multiline string contents must not be folded:\n{sliced}"
    );
    let (_, macros_section) = sliced
        .split_once("[macros]")
        .unwrap_or_else(|| panic!("missing [macros] footer:\n{sliced}"));
    assert!(macros_section.contains("REM = "));
    assert!(macros_section.contains("span_warning(t) = "));

    // --raw --macros none preserves comments/unfolded calls and omits [macros].
    let raw = run_ok(
        dm_index_cmd(repo.path(), &db)
            .args(["--dme", "tgstation.dme", "--fold-macro", "LANG"])
            .args([
                "proc",
                "on_mob_life",
                "--owner",
                "rezadone",
                "--code",
                "--raw",
                "--macros",
                "none",
            ]),
    );
    assert!(raw.contains("zh i18n comment"));
    assert!(raw.contains("LANG(\"datum.1a2b3c\", null)"));
    assert!(!raw.contains("[macros]"));

    // children --depth 1 stops at direct subtypes; unlimited depth includes rezadone/granibitaluri.
    let depth1 = run_json(
        dm_index_cmd(repo.path(), &db)
            .args(["--dme", "tgstation.dme", "--json"])
            .args(["children", "/datum/reagent", "--depth", "1"]),
    );
    let d1_paths: Vec<&str> = depth1["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["path"].as_str().unwrap())
        .collect();
    assert_eq!(d1_paths, vec!["/datum/reagent/medicine"]);

    let full = run_json(
        dm_index_cmd(repo.path(), &db)
            .args(["--dme", "tgstation.dme", "--json"])
            .args(["children", "/datum/reagent"]),
    );
    let full_paths: Vec<&str> = full["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["path"].as_str().unwrap())
        .collect();
    assert!(full_paths.contains(&"/datum/reagent/medicine/rezadone"));
    assert!(full_paths.contains(&"/datum/reagent/medicine/granibitaluri"));
}

#[test]
fn tianguan_signal_and_recipe_cross_system_refs() {
    let repo = TempRepo::new("signal_recipe_refs");
    let signals = "code/__DEFINES/signals.dm";
    let reagents = "code/modules/reagents/chemistry/reagents/medicine_reagents.dm";
    let mob_life = "code/modules/reagents/chemistry/holder/mob_life.dm";
    let allergic = "code/datums/quirks/negative_quirks/allergic.dm";
    let zubbers_allergy = "modular_zubbers/code/datums/quirks/negative_quirks/allergies.dm";
    let recipes = "code/modules/reagents/chemistry/recipes/others.dm";

    repo.write_file(
        signals,
        indoc! {r#"
            #define COMSIG_MOB_REAGENT_TICK "mob_reagent_tick"
            #define COMSIG_MOB_STOP_REAGENT_METABOLISM 1
            #define PROC_REF(x) .proc/##x
            #define SEND_SIGNAL(target, sig) (target ? sig : 0)
            #define RegisterSignal(target, sig, proc_ref) (target && sig && proc_ref)
        "#},
    );
    repo.write_file(
        reagents,
        indoc! {r#"
            /datum/reagent
            /datum/reagent/medicine/epinephrine
            /datum/reagent/medicine/granibitaluri
            /datum/reagent/toxin/histamine
            /datum/reagent/bluespace
            /datum/reagent/plasma
            /datum/reagent/consumable/caramel
            /datum/reagent/eigenstate
        "#},
    );
    repo.write_file(
        mob_life,
        indoc! {r#"
            /datum/reagents/proc/metabolize(mob/living/owner)
                if(SEND_SIGNAL(owner, COMSIG_MOB_REAGENT_TICK) & COMSIG_MOB_STOP_REAGENT_METABOLISM)
                    return
        "#},
    );
    repo.write_file(
        allergic,
        indoc! {r#"
            /datum/quirk/allergic
            /datum/quirk/allergic/proc/on_add(mob/living/owner)
                RegisterSignal(owner, COMSIG_MOB_REAGENT_TICK, PROC_REF(block_metab))
            /datum/quirk/allergic/proc/block_metab(mob/living/owner)
                if(owner)
                    return /datum/reagent/medicine/epinephrine
                return /datum/reagent/toxin/histamine
        "#},
    );
    repo.write_file(
        zubbers_allergy,
        indoc! {r#"
            /datum/quirk/allergic/block_metab(mob/living/owner)
                if(!owner)
                    return /datum/reagent/medicine/granibitaluri
                return COMSIG_MOB_STOP_REAGENT_METABOLISM
        "#},
    );
    repo.write_file(
        recipes,
        indoc! {r#"
            /datum/chemical_reaction
                var/list/required_reagents
                var/list/results
            /datum/chemical_reaction/eigenstate
                required_reagents = list(
                    /datum/reagent/bluespace = 1,
                    /datum/reagent/plasma = 1,
                    /datum/reagent/consumable/caramel = 1,
                )
                results = list(/datum/reagent/eigenstate = 3)
        "#},
    );
    repo.write_dme(
        "tgstation.dme",
        &[
            signals,
            reagents,
            mob_life,
            allergic,
            zubbers_allergy,
            recipes,
        ],
    );

    let db = repo.db_path();
    run_ok(dm_index_cmd(repo.path(), &db).args(["--dme", "tgstation.dme", "index"]));

    let tick_refs = run_json(dm_index_cmd(repo.path(), &db).args([
        "--json",
        "refs",
        "COMSIG_MOB_REAGENT_TICK",
        "--kind",
        "macro",
    ]));
    let tick_files: Vec<&str> = tick_refs["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["file"].as_str().unwrap())
        .collect();
    assert!(
        tick_files.contains(&mob_life) && tick_files.contains(&allergic),
        "expected both mob_life.dm and allergic.dm in {tick_files:?}"
    );

    let stop_refs = run_json(dm_index_cmd(repo.path(), &db).args([
        "--json",
        "refs",
        "COMSIG_MOB_STOP_REAGENT_METABOLISM",
        "--kind",
        "macro",
        "--file",
        "modular_zubbers/",
    ]));
    let stop_files: Vec<&str> = stop_refs["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["file"].as_str().unwrap())
        .collect();
    assert_eq!(stop_files, vec![zubbers_allergy]);

    let caramel_refs = run_json(dm_index_cmd(repo.path(), &db).args([
        "--json",
        "refs",
        "/datum/reagent/consumable/caramel",
        "--kind",
        "type",
    ]));
    assert!(
        caramel_refs["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["file"] == recipes),
        "expected caramel ref in {recipes}: {caramel_refs}"
    );

    let epi_refs = run_json(dm_index_cmd(repo.path(), &db).args([
        "--json",
        "refs",
        "/datum/reagent/medicine/epinephrine",
        "--kind",
        "type",
    ]));
    assert!(
        epi_refs["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["file"] == allergic),
        "expected epinephrine ref in {allergic}: {epi_refs}"
    );

    let recipe_outline =
        run_json(dm_index_cmd(repo.path(), &db).args(["--json", "file", "recipes/others.dm"]));
    assert_eq!(recipe_outline["file"], recipes);
    assert!(
        recipe_outline["types"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v[0] == "/datum/chemical_reaction/eigenstate"),
        "expected eigenstate reaction in outline: {recipe_outline}"
    );

    let macros = run_json(dm_index_cmd(repo.path(), &db).args([
        "--json",
        "macro",
        "COMSIG_MOB_REAGENT_TICK",
        "COMSIG_MOB_STOP_REAGENT_METABOLISM",
        "NONEXISTENT_SIG",
    ]));
    assert_eq!(macros["items"].as_array().unwrap().len(), 2);
    assert_eq!(macros["missing"], serde_json::json!(["NONEXISTENT_SIG"]));
}

#[test]
fn tianguan_cli_lifecycle_auto_rebuild_no_auto_index_and_budget_guard() {
    let repo = TempRepo::new("cli_lifecycle");
    let reagents = "code/modules/reagents/medicine.dm";
    let mut initial = String::from("/datum/reagent/medicine/saline\n");
    for i in 0..20 {
        initial.push_str(&format!("/datum/reagent/medicine/sample_{i:02}\n"));
    }
    repo.write_file(reagents, &initial);
    repo.write_dme("tgstation.dme", &[reagents]);

    repo.run_git(&["init"]);
    repo.run_git(&["config", "user.email", "test@example.com"]);
    repo.run_git(&["config", "user.name", "Test"]);
    repo.run_git(&["add", "tgstation.dme", reagents]);
    repo.run_git(&["commit", "-m", "initial reagents"]);

    let db = repo.db_path();

    // status and --no-auto-index queries must fail before DB exists.
    assert!(
        !run_cmd(dm_index_cmd(repo.path(), &db).arg("status"))
            .status
            .success()
    );
    assert!(
        !run_cmd(dm_index_cmd(repo.path(), &db).args([
            "--dme",
            "tgstation.dme",
            "--no-auto-index",
            "find",
            "saline"
        ]))
        .status
        .success()
    );

    // Explicit index builds DB cleanly.
    let built = run_json(dm_index_cmd(repo.path(), &db).args([
        "--dme",
        "tgstation.dme",
        "--json",
        "index",
    ]));
    assert_eq!(built["rebuilt"], true);
    assert_eq!(built["stale"], false);
    assert_eq!(built["dirty"], false);

    // Re-running index without --force is a no-op.
    let up_to_date =
        run_ok(dm_index_cmd(repo.path(), &db).args(["--dme", "tgstation.dme", "index"]));
    assert!(
        up_to_date.contains("index up-to-date"),
        "expected up-to-date message, got:\n{up_to_date}"
    );

    // Modifying a tracked file marks worktree dirty without advancing HEAD.
    repo.write_file(
        reagents,
        &format!("{initial}/datum/reagent/medicine/cryoxadone\n"),
    );
    let dirty_status = run_json(dm_index_cmd(repo.path(), &db).args(["--json", "status"]));
    assert_eq!(dirty_status["dirty"], true);

    // Committing advances HEAD, making the index stale.
    repo.run_git(&["add", reagents]);
    repo.run_git(&["commit", "-m", "add cryoxadone"]);
    let stale_status = run_json(dm_index_cmd(repo.path(), &db).args(["--json", "status"]));
    assert_eq!(stale_status["stale"], true);
    assert_eq!(stale_status["dirty"], false);

    assert!(
        !run_cmd(dm_index_cmd(repo.path(), &db).args([
            "--dme",
            "tgstation.dme",
            "--no-auto-index",
            "find",
            "cryoxadone"
        ]))
        .status
        .success()
    );

    // Auto-index rebuilds seamlessly on query.
    let found = run_json(dm_index_cmd(repo.path(), &db).args([
        "--dme",
        "tgstation.dme",
        "--json",
        "find",
        "cryoxadone",
    ]));
    assert!(
        found["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == "/datum/reagent/medicine/cryoxadone"),
        "expected cryoxadone after auto-rebuild: {found}"
    );

    // Budget guard truncates compact JSON at --max-tokens 60 and disables truncation at 0.
    let truncated_raw = run_ok(dm_index_cmd(repo.path(), &db).args([
        "--max-tokens",
        "60",
        "--json",
        "find",
        "reagent",
    ]));
    assert!(!truncated_raw.contains("\n  "), "expected compact JSON");
    let truncated: Value = serde_json::from_str(&truncated_raw).expect("valid JSON");
    assert_eq!(truncated["truncated"], true);

    let unlimited = run_json(dm_index_cmd(repo.path(), &db).args([
        "--max-tokens",
        "0",
        "--json",
        "find",
        "reagent",
    ]));
    assert_eq!(unlimited["truncated"], false);
    assert!(unlimited["items"].as_array().unwrap().len() >= 20);
}

#[test]
fn tianguan_ambiguous_symbols_and_conditional_macro_redefinition() {
    let repo = TempRepo::new("ambiguity_and_macros");
    let blood = "code/__DEFINES/blood.dm";
    let tianguan_defs = "modular_tianguan/defines.dm";
    let med = "modular_skyrat/modules/modular_reagents/code/reagents/medicine.dm";

    repo.write_file(
        blood,
        indoc! {r#"
            #define TIANGUAN_BALANCE 1
            #define BLOOD_VOLUME_NORMAL 560
        "#},
    );
    repo.write_file(
        tianguan_defs,
        indoc! {r#"
            #ifdef TIANGUAN_BALANCE
            #undef BLOOD_VOLUME_NORMAL
            #define BLOOD_VOLUME_NORMAL 600
            #endif
        "#},
    );
    repo.write_file(
        med,
        indoc! {r#"
            /datum/reagent/proc/on_mob_life(mob/M)
                return
            /datum/reagent/medicine/lidocaine
            /datum/reagent/medicine/lidocaine/on_mob_life(mob/M)
                return "medicine_lidocaine"
            /datum/reagent/inverse/lidocaine
            /datum/reagent/inverse/lidocaine/on_mob_life(mob/M)
                return "inverse_lidocaine"
        "#},
    );
    repo.write_dme("tgstation.dme", &[blood, tianguan_defs, med]);

    let db = repo.db_path();
    run_ok(dm_index_cmd(repo.path(), &db).args(["--dme", "tgstation.dme", "index"]));

    // Ambiguous short name reports both medicine and inverse lidocaine.
    let amb = run_json(dm_index_cmd(repo.path(), &db).args(["--json", "type", "lidocaine"]));
    let amb_str = amb["ambiguous"].to_string();
    assert!(
        amb_str.contains("/datum/reagent/medicine/lidocaine"),
        "{amb}"
    );
    assert!(
        amb_str.contains("/datum/reagent/inverse/lidocaine"),
        "{amb}"
    );

    // Partial qualified path resolves uniquely.
    let unique =
        run_json(dm_index_cmd(repo.path(), &db).args(["--json", "type", "/medicine/lidocaine"]));
    assert_eq!(
        unique["items"][0]["path"],
        "/datum/reagent/medicine/lidocaine"
    );

    // --owner isolates the inverse proc implementation.
    let inverse_proc = run_ok(dm_index_cmd(repo.path(), &db).args([
        "proc",
        "on_mob_life",
        "--owner",
        "inverse",
        "--code",
    ]));
    assert!(inverse_proc.contains("inverse_lidocaine"));
    assert!(!inverse_proc.contains("medicine_lidocaine"));

    // Conditional #ifdef + #undef + #define keeps full load_order history, ending on Tianguan override.
    let blood_macro =
        run_json(dm_index_cmd(repo.path(), &db).args(["--json", "macro", "BLOOD_VOLUME_NORMAL"]));
    let defs = blood_macro["items"].as_array().expect("macro items array");
    assert_eq!(
        defs.len(),
        2,
        "expected base and override definitions: {blood_macro}"
    );
    assert_eq!(defs[0]["body"], "560");
    assert_eq!(defs[0]["file"], blood);
    assert_eq!(defs[1]["body"], "600");
    assert_eq!(defs[1]["file"], tianguan_defs);
}

#[test]
fn default_xdg_cache_shared_across_paths_and_env_vars() {
    let repo = TempRepo::new("xdg_env");
    let cache = tempfile::Builder::new()
        .prefix("dm_index_xdg_")
        .tempdir()
        .expect("create xdg cache dir");
    let code = "code/reagent.dm";
    repo.write_file(
        code,
        indoc! {r#"
            /datum/reagent/env_test
                var/ph = 7.4
        "#},
    );
    repo.write_dme("env_test.dme", &[code]);

    // 1. Default --db writes under $XDG_CACHE_HOME/dm-index/ without touching repo root.
    let mut cmd_abs = Command::new(env!("CARGO_BIN_EXE_dm-index"));
    cmd_abs
        .env("XDG_CACHE_HOME", cache.path())
        .env_remove("DM_INDEX_ROOT")
        .env_remove("DM_INDEX_DB")
        .args(["--root"])
        .arg(repo.path())
        .args(["--json", "index"]);
    let idx_abs = run_json(&mut cmd_abs);
    let db_from_abs = PathBuf::from(idx_abs["db"].as_str().expect("db path"));
    assert!(
        db_from_abs.starts_with(cache.path().join("dm-index")),
        "expected db under XDG_CACHE_HOME/dm-index, got {}",
        db_from_abs.display()
    );
    assert!(db_from_abs.exists());
    assert!(
        !repo.path().join(".dm-index.sqlite").exists(),
        "repo root should stay clean"
    );

    // 2. Running from inside repo with `--root .` hits the exact same shared cache file.
    let mut cmd_rel = Command::new(env!("CARGO_BIN_EXE_dm-index"));
    cmd_rel
        .current_dir(repo.path())
        .env("XDG_CACHE_HOME", cache.path())
        .env_remove("DM_INDEX_ROOT")
        .env_remove("DM_INDEX_DB")
        .args(["--json", "status"]);
    let status_rel = run_json(&mut cmd_rel);
    assert_eq!(
        PathBuf::from(status_rel["db"].as_str().expect("status db")),
        db_from_abs
    );
    assert_eq!(status_rel["stale"], false);

    // 3. DM_INDEX_ROOT and DM_INDEX_DB work without passing CLI flags.
    let custom_db = cache.path().join("custom-env.sqlite");
    let mut cmd_env = Command::new(env!("CARGO_BIN_EXE_dm-index"));
    cmd_env
        .env("XDG_CACHE_HOME", cache.path())
        .env("DM_INDEX_ROOT", repo.path())
        .env("DM_INDEX_DB", &custom_db)
        .args(["--json", "type", "env_test"]);
    let env_type = run_json(&mut cmd_env);
    assert_eq!(env_type["items"][0]["path"], "/datum/reagent/env_test");
    assert!(custom_db.exists(), "DM_INDEX_DB should be created and used");

    // 4. Explicit --db flag overrides DM_INDEX_DB.
    let cli_db = cache.path().join("cli-override.sqlite");
    let mut cmd_override = Command::new(env!("CARGO_BIN_EXE_dm-index"));
    cmd_override
        .env("DM_INDEX_ROOT", repo.path())
        .env("DM_INDEX_DB", &custom_db)
        .arg("--db")
        .arg(&cli_db)
        .args(["--json", "index"]);
    let override_res = run_json(&mut cmd_override);
    assert_eq!(
        PathBuf::from(override_res["db"].as_str().expect("override db")),
        cli_db
    );
    assert!(cli_db.exists());
}

#[test]
fn cache_ls_prune_and_clear_lifecycle() {
    let cache = tempfile::Builder::new()
        .prefix("dm_index_cache_cmd_")
        .tempdir()
        .expect("create xdg cache dir");
    let cache_root = cache.path().join("dm-index");

    // Create two repos: live_repo stays, orphan_repo will be deleted.
    let live_repo = TempRepo::new("cache_live");
    live_repo.write_file("a.dm", "/datum/live_item\n");
    live_repo.write_dme("live.dme", &["a.dm"]);

    let orphan_repo = TempRepo::new("cache_orphan");
    orphan_repo.write_file("b.dm", "/datum/orphan_item\n");
    orphan_repo.write_dme("orphan.dme", &["b.dm"]);

    let run_with_cache = |args: &[&str]| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dm-index"));
        cmd.env("XDG_CACHE_HOME", cache.path())
            .env_remove("DM_INDEX_ROOT")
            .env_remove("DM_INDEX_DB")
            .args(args);
        cmd
    };

    let live_idx = run_json(&mut run_with_cache(&[
        "--root",
        live_repo.path().to_str().unwrap(),
        "--json",
        "index",
    ]));
    let live_db = PathBuf::from(live_idx["db"].as_str().unwrap());

    let orphan_idx = run_json(&mut run_with_cache(&[
        "--root",
        orphan_repo.path().to_str().unwrap(),
        "--json",
        "index",
    ]));
    let orphan_db = PathBuf::from(orphan_idx["db"].as_str().unwrap());
    drop(orphan_repo);

    // Plant a corrupt sqlite, a stale-schema sqlite, a fresh temp file, and an unrelated file.
    let corrupt_db = cache_root.join("corrupt-0000000000000000.sqlite");
    fs::write(&corrupt_db, b"not a valid sqlite file").unwrap();

    let stale_db = cache_root.join("stale-0000000000000000.sqlite");
    fs::copy(&live_db, &stale_db).unwrap();
    {
        let conn = rusqlite::Connection::open(&stale_db).unwrap();
        conn.execute(
            "UPDATE meta SET value = '0' WHERE key = 'schema_version'",
            [],
        )
        .unwrap();
    }

    let fresh_tmp = cache_root.join(".dm-index-active.sqlite.tmp");
    fs::write(&fresh_tmp, b"in-progress").unwrap();

    let unrelated = cache_root.join("notes.txt");
    fs::write(&unrelated, b"keep me").unwrap();

    // 1. `cache ls --json` classifies all managed entries and ignores unrelated files.
    let ls = run_json(&mut run_with_cache(&["--json", "cache", "ls"]));
    assert_eq!(ls["total_files"], 5, "{ls}");
    let entries = ls["entries"].as_array().unwrap();
    let status_of = |p: &Path| {
        entries
            .iter()
            .find(|e| e["path"] == p.to_str().unwrap())
            .and_then(|e| e["status"].as_str())
            .unwrap_or("missing")
    };
    assert_eq!(status_of(&live_db), "ok");
    assert_eq!(status_of(&orphan_db), "orphan");
    assert_eq!(status_of(&corrupt_db), "corrupt");
    assert_eq!(status_of(&stale_db), "stale-schema");
    assert_eq!(status_of(&fresh_tmp), "temp");

    // 2. `cache prune --dry-run` reports orphan/corrupt/stale-schema without deleting.
    let dry = run_json(&mut run_with_cache(&[
        "--json",
        "cache",
        "prune",
        "--dry-run",
    ]));
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["removed_files"], 3, "{dry}");
    assert!(orphan_db.exists() && corrupt_db.exists() && stale_db.exists());

    // 3. `cache prune` deletes orphan/corrupt/stale-schema, keeps live_db, fresh_tmp, and unrelated.
    let pruned = run_json(&mut run_with_cache(&["--json", "cache", "prune"]));
    assert_eq!(pruned["dry_run"], false);
    assert_eq!(pruned["removed_files"], 3, "{pruned}");
    assert!(!orphan_db.exists() && !corrupt_db.exists() && !stale_db.exists());
    assert!(live_db.exists());
    assert!(fresh_tmp.exists(), "fresh temp file must not be pruned");
    assert!(unrelated.exists(), "unrelated file must never be touched");

    // 4. `cache prune --older-than 0` removes live_db.
    let aged = run_json(&mut run_with_cache(&[
        "--json",
        "cache",
        "prune",
        "--older-than",
        "0",
    ]));
    assert_eq!(aged["removed_files"], 1, "{aged}");
    assert!(!live_db.exists());
    assert!(fresh_tmp.exists());

    // 5. `cache clear` removes remaining managed files (including fresh_tmp) but keeps unrelated.
    let cleared = run_json(&mut run_with_cache(&["--json", "cache", "clear"]));
    assert_eq!(cleared["removed_files"], 1, "{cleared}");
    assert!(!fresh_tmp.exists());
    assert!(unrelated.exists());
}
