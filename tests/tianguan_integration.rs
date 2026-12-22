use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use indoc::indoc;
use serde_json::Value;

static REPO_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempRepo(PathBuf);

impl TempRepo {
    fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = REPO_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("dm_index_it_{name}_{nanos}_{seq}"));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn db_path(&self) -> PathBuf {
        self.0.join(".dm-index.sqlite")
    }

    fn write_file(&self, rel: &str, content: &str) {
        let full = self.0.join(rel);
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
            .arg(&self.0)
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

impl Drop for TempRepo {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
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
    let skyrat = "modular_skyrat/master_files/code/modules/reagents/medicine_reagents/medicine_reagents.dm";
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
    let i_base = sliced.find(base_reagents).expect("missing base reagent impl");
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

    // --raw --no-macros preserves comments/unfolded calls and omits [macros].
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
                "--no-macros",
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
        &[signals, reagents, mob_life, allergic, zubbers_allergy, recipes],
    );

    let db = repo.db_path();
    run_ok(dm_index_cmd(repo.path(), &db).args(["--dme", "tgstation.dme", "index"]));

    let tick_refs = run_json(
        dm_index_cmd(repo.path(), &db)
            .args(["--json", "refs", "COMSIG_MOB_REAGENT_TICK", "--kind", "macro"]),
    );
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

    let stop_refs = run_json(
        dm_index_cmd(repo.path(), &db).args([
            "--json",
            "refs",
            "COMSIG_MOB_STOP_REAGENT_METABOLISM",
            "--kind",
            "macro",
            "--file",
            "modular_zubbers/",
        ]),
    );
    let stop_files: Vec<&str> = stop_refs["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["file"].as_str().unwrap())
        .collect();
    assert_eq!(stop_files, vec![zubbers_allergy]);

    let caramel_refs = run_json(
        dm_index_cmd(repo.path(), &db).args([
            "--json",
            "refs",
            "/datum/reagent/consumable/caramel",
            "--kind",
            "type",
        ]),
    );
    assert!(
        caramel_refs["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["file"] == recipes),
        "expected caramel ref in {recipes}: {caramel_refs}"
    );

    let epi_refs = run_json(
        dm_index_cmd(repo.path(), &db).args([
            "--json",
            "refs",
            "/datum/reagent/medicine/epinephrine",
            "--kind",
            "type",
        ]),
    );
    assert!(
        epi_refs["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["file"] == allergic),
        "expected epinephrine ref in {allergic}: {epi_refs}"
    );

    let recipe_outline = run_json(
        dm_index_cmd(repo.path(), &db).args(["--json", "file", "recipes/others.dm"]),
    );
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
        !run_cmd(
            dm_index_cmd(repo.path(), &db)
                .args(["--dme", "tgstation.dme", "--no-auto-index", "find", "saline"])
        )
        .status
        .success()
    );

    // Explicit index builds DB cleanly.
    let built = run_json(
        dm_index_cmd(repo.path(), &db).args(["--dme", "tgstation.dme", "--json", "index"]),
    );
    assert_eq!(built["rebuilt"], true);
    assert_eq!(built["stale"], false);
    assert_eq!(built["dirty"], false);

    // Re-running index without --force is a no-op.
    let up_to_date = run_ok(
        dm_index_cmd(repo.path(), &db).args(["--dme", "tgstation.dme", "index"]),
    );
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
        !run_cmd(
            dm_index_cmd(repo.path(), &db)
                .args(["--dme", "tgstation.dme", "--no-auto-index", "find", "cryoxadone"])
        )
        .status
        .success()
    );

    // Auto-index rebuilds seamlessly on query.
    let found = run_json(
        dm_index_cmd(repo.path(), &db)
            .args(["--dme", "tgstation.dme", "--json", "find", "cryoxadone"]),
    );
    assert!(
        found["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["path"] == "/datum/reagent/medicine/cryoxadone"),
        "expected cryoxadone after auto-rebuild: {found}"
    );

    // Budget guard truncates compact JSON at --max-tokens 60 and disables truncation at 0.
    let truncated_raw = run_ok(
        dm_index_cmd(repo.path(), &db)
            .args(["--max-tokens", "60", "--json", "find", "reagent"]),
    );
    assert!(!truncated_raw.contains("\n  "), "expected compact JSON");
    let truncated: Value = serde_json::from_str(&truncated_raw).expect("valid JSON");
    assert_eq!(truncated["truncated"], true);

    let unlimited = run_json(
        dm_index_cmd(repo.path(), &db)
            .args(["--max-tokens", "0", "--json", "find", "reagent"]),
    );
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
    assert!(amb_str.contains("/datum/reagent/medicine/lidocaine"), "{amb}");
    assert!(amb_str.contains("/datum/reagent/inverse/lidocaine"), "{amb}");

    // Partial qualified path resolves uniquely.
    let unique = run_json(
        dm_index_cmd(repo.path(), &db).args(["--json", "type", "/medicine/lidocaine"]),
    );
    assert_eq!(unique["items"][0]["path"], "/datum/reagent/medicine/lidocaine");

    // --owner isolates the inverse proc implementation.
    let inverse_proc = run_ok(
        dm_index_cmd(repo.path(), &db).args(["proc", "on_mob_life", "--owner", "inverse", "--code"]),
    );
    assert!(inverse_proc.contains("inverse_lidocaine"));
    assert!(!inverse_proc.contains("medicine_lidocaine"));

    // Conditional #ifdef + #undef + #define keeps full load_order history, ending on Tianguan override.
    let blood_macro = run_json(
        dm_index_cmd(repo.path(), &db).args(["--json", "macro", "BLOOD_VOLUME_NORMAL"]),
    );
    let defs = blood_macro["items"].as_array().expect("macro items array");
    assert_eq!(defs.len(), 2, "expected base and override definitions: {blood_macro}");
    assert_eq!(defs[0]["body"], "560");
    assert_eq!(defs[0]["file"], blood);
    assert_eq!(defs[1]["body"], "600");
    assert_eq!(defs[1]["file"], tianguan_defs);
}
