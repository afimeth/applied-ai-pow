#!/usr/bin/env python3
"""n4-localeval: cheap, compiler-checked coding tasks for local models behind n4-modeld.
Usage: eval.py MODEL [MODEL...]   (env N4_URL, default http://127.0.0.1:8795)
Scores pass@1 (greedy), prints per-task result + wall time, writes results/<model>.json."""
import json, os, re, shlex, subprocess, sys, tempfile, time, urllib.request

URL = os.environ.get("N4_URL", "http://127.0.0.1:8795")
REPAIR = os.environ.get("N4_REPAIR", "1") != "0"
HERE = os.path.dirname(os.path.abspath(__file__))

RULES = {
    "java": "Java 21. No package line. Do NOT mark top-level classes public. Imports are allowed at the top. No main method.",
    "rust": "Rust 2021, std only, no external crates. No fn main. Do not write tests.",
    "js": "Plain JavaScript functions for Node 22. No imports, no exports, no module.exports, no classes required.",
}

TASKS = [
    ("java-slug", "java", "Write class Slug with static String slugify(String s): lowercase; every run of characters that are not a-z or 0-9 becomes a single '-'; no leading or trailing '-'.",
     'class Main{public static void main(String[] a){'
     'check(Slug.slugify("Hello, World!"),"hello-world");check(Slug.slugify("  A--B  c "),"a-b-c");'
     'check(Slug.slugify("___"),"");check(Slug.slugify("Rust 2021 & Java21"),"rust-2021-java21");System.out.println("OK");}'
     'static void check(String g,String w){if(!g.equals(w))throw new AssertionError(g+" != "+w);}}'),
    ("java-lru", "java", "Write generic class LruCache<K,V> with constructor LruCache(int capacity), V get(K key) returning null when missing, void put(K key, V value). When full, put evicts the least recently used entry (get and put both count as use).",
     'class Main{public static void main(String[] a){LruCache<String,Integer> c=new LruCache<>(2);'
     'c.put("a",1);c.put("b",2);if(c.get("a")!=1)throw new AssertionError("a");c.put("c",3);'
     'if(c.get("b")!=null)throw new AssertionError("b should be evicted");if(c.get("c")!=3)throw new AssertionError("c");'
     'c.put("a",9);c.put("d",4);if(c.get("c")!=null)throw new AssertionError("c evicted");if(c.get("a")!=9)throw new AssertionError("a9");System.out.println("OK");}}'),
    ("java-median", "java", "Write class Stats with static double median(int[] xs). Do not modify the input array. For an even count return the mean of the two middle values. Throw IllegalArgumentException for an empty array.",
     'class Main{public static void main(String[] a){int[] x={5,1,3};if(Stats.median(x)!=3.0)throw new AssertionError("odd");'
     'if(x[0]!=5)throw new AssertionError("mutated");if(Stats.median(new int[]{4,1,2,3})!=2.5)throw new AssertionError("even");'
     'try{Stats.median(new int[0]);throw new AssertionError("no throw");}catch(IllegalArgumentException e){}System.out.println("OK");}}'),
    ("java-counter", "java", "Write class Counter that is thread-safe, with void increment() and long get().",
     'class Main{public static void main(String[] a)throws Exception{Counter c=new Counter();Thread[] t=new Thread[8];'
     'for(int i=0;i<8;i++){t[i]=new Thread(()->{for(int j=0;j<100000;j++)c.increment();});t[i].start();}'
     'for(Thread x:t)x.join();if(c.get()!=800000)throw new AssertionError(""+c.get());System.out.println("OK");}}'),
    ("java-kv", "java", "Write class KvParser with static java.util.Map<String,String> parse(String s) for input like \"a=1; b = two ;c=\". Pairs are separated by ';', keys and values are trimmed, empty segments are skipped, a segment without '=' throws IllegalArgumentException. Keep insertion order.",
     'class Main{public static void main(String[] a){var m=KvParser.parse("a=1; b = two ;c=;;");'
     'if(!m.toString().equals("{a=1, b=two, c=}"))throw new AssertionError(m.toString());'
     'try{KvParser.parse("x=1;oops");throw new AssertionError("no throw");}catch(IllegalArgumentException e){}System.out.println("OK");}}'),
    ("rust-freq", "rust", "Write pub fn word_freq(s: &str) -> std::collections::HashMap<String, usize> counting words case-insensitively; words are maximal runs of ASCII alphanumeric characters.",
     '#[cfg(test)] mod harness_t { use super::*; #[test] fn t(){ let m=word_freq("The cat, the HAT; the end."); '
     'assert_eq!(m["the"],3); assert_eq!(m["cat"],1); assert_eq!(m.len(),4); assert!(word_freq("  ").is_empty()); } }'),
    ("rust-balanced", "rust", "Write pub fn is_balanced(s: &str) -> bool that checks (), [] and {} are balanced and properly nested; other characters are ignored.",
     '#[cfg(test)] mod harness_t { use super::*; #[test] fn t(){ assert!(is_balanced("a(b[c]{d})")); assert!(!is_balanced("(]")); '
     'assert!(!is_balanced("((")); assert!(!is_balanced(")(")); assert!(is_balanced("")); } }'),
    ("rust-stack", "rust", "Write pub struct Stack<T> with pub fn new() -> Self, pub fn push(&mut self, v: T), pub fn pop(&mut self) -> Option<T>, pub fn peek(&self) -> Option<&T>, pub fn len(&self) -> usize, pub fn is_empty(&self) -> bool.",
     '#[cfg(test)] mod harness_t { use super::*; #[test] fn t(){ let mut s=Stack::new(); assert!(s.is_empty()); s.push(1); s.push(2); '
     'assert_eq!(s.peek(),Some(&2)); assert_eq!(s.len(),2); assert_eq!(s.pop(),Some(2)); assert_eq!(s.pop(),Some(1)); assert_eq!(s.pop(),None); '
     'let mut t: Stack<String> = Stack::new(); t.push("x".into()); assert_eq!(t.len(),1); } }'),
    ("rust-duration", "rust", "Write pub fn parse_duration(s: &str) -> Option<u64> converting strings like \"1h30m15s\", \"45s\", \"2h\" to seconds. Units h, m, s must appear at most once each and in that order; each needs digits before it. Return None for empty or invalid input.",
     '#[cfg(test)] mod harness_t { use super::*; #[test] fn t(){ assert_eq!(parse_duration("1h30m15s"),Some(5415)); assert_eq!(parse_duration("45s"),Some(45)); '
     'assert_eq!(parse_duration("2h"),Some(7200)); assert_eq!(parse_duration(""),None); assert_eq!(parse_duration("5x"),None); '
     'assert_eq!(parse_duration("m"),None); assert_eq!(parse_duration("10s5m"),None); } }'),
    ("rust-rle", "rust", "Write pub fn rle(s: &str) -> String run-length encoding each run as the character followed by its count, e.g. \"aaabcc\" -> \"a3b1c2\". Works on Unicode chars.",
     '#[cfg(test)] mod harness_t { use super::*; #[test] fn t(){ assert_eq!(rle("aaabcc"),"a3b1c2"); assert_eq!(rle(""),""); assert_eq!(rle("ğğü"),"ğ2ü1"); } }'),
    ("js-lerp", "js", "Write function lerpVec3(a, b, t) where a and b are {x,y,z} objects; return a new {x,y,z} linearly interpolated; do not mutate inputs.",
     'const assert=require("assert");const a={x:0,y:0,z:0},b={x:10,y:-2,z:4};assert.deepStrictEqual(lerpVec3(a,b,0.5),{x:5,y:-1,z:2});'
     'assert.deepStrictEqual(a,{x:0,y:0,z:0});assert.deepStrictEqual(lerpVec3(a,b,1),b);console.log("OK");'),
    ("js-bbox", "js", "Write function bbox(points) taking an array of {x,y,z}; return {min:{x,y,z}, max:{x,y,z}}; return null for an empty array.",
     'const assert=require("assert");assert.deepStrictEqual(bbox([{x:1,y:5,z:-1},{x:-2,y:0,z:3}]),{min:{x:-2,y:0,z:-1},max:{x:1,y:5,z:3}});'
     'assert.strictEqual(bbox([]),null);console.log("OK");'),
    ("js-rotY", "js", "Write function rotateY(p, angle) rotating point {x,y,z} around the Y axis by angle radians using the right-handed convention of three.js (x' = x*cos + z*sin, z' = -x*sin + z*cos); return a new object.",
     'const assert=require("assert");const r=rotateY({x:1,y:2,z:0},Math.PI/2);const c=(g,w)=>assert.ok(Math.abs(g-w)<1e-9,g+" vs "+w);'
     'c(r.x,0);c(r.y,2);c(r.z,-1);const q=rotateY({x:0,y:0,z:1},Math.PI/2);c(q.x,1);c(q.z,0);console.log("OK");'),
]


def ask(model, lang, spec, prev=None, err=None):
    prompt = f"{spec}\n\nRules: {RULES[lang]}\nAnswer with exactly one fenced code block and nothing else."
    msgs = [{"role": "user", "content": prompt}]
    if prev is not None:
        msgs += [{"role": "assistant", "content": f"```\n{prev}```"},
                 {"role": "user", "content": "The compiler/test run failed:\n" + "\n".join(err)[-1500:]
                  + "\nFix it. Answer with exactly one fenced code block and nothing else."}]
    body = json.dumps({"model": model, "messages": msgs, "temperature": 0,
                       "max_tokens": 2500, "chat_template_kwargs": {"enable_thinking": False}}).encode()
    t0 = time.time()
    req = urllib.request.Request(URL + "/v1/chat/completions", body, {"Content-Type": "application/json"})
    with urllib.request.urlopen(req, timeout=900) as r:
        d = json.load(r)
    txt = d["choices"][0]["message"].get("content") or ""
    m = re.findall(r"```[a-zA-Z0-9_+-]*\n(.*?)```", txt, re.S)
    return (m[0] if m else txt), time.time() - t0, d.get("usage", {}).get("completion_tokens")


CHECK_HOST = os.environ.get("N4_CHECK_HOST", "server-node")   # "" = run locally
REMOTE = {
    "java": 'cat > "$d/Sol.java" && javac -d "$d" "$d/Sol.java" && java -cp "$d" Main',
    "rust": 'cat > "$d/sol.rs" && rustc --edition 2021 --test -A warnings "$d/sol.rs" -o "$d/t" && "$d/t" -q',
    "js": 'cat > "$d/sol.js" && node "$d/sol.js"',
}


def check(lang, code, test):
    """Compile + run on CHECK_HOST (keeps compilers off the GPU box). Source goes over ssh stdin."""
    src = code + "\n" + test
    script = 'd=$(mktemp -d); trap \'rm -rf "$d"\' EXIT; ' + REMOTE[lang]
    argv = (["ssh", "-o", "BatchMode=yes", CHECK_HOST, "bash", "-lc", shlex.quote(script)] if CHECK_HOST
            else ["bash", "-c", script])
    p = subprocess.run(argv, input=src, capture_output=True, text=True, timeout=180)
    if p.returncode:
        out = (p.stderr + "\n" + p.stdout).strip().splitlines()
        return False, [l for l in out if l.strip()][:25] or ["rc!=0"]
    return True, []


def main():
    os.makedirs(f"{HERE}/results", exist_ok=True)
    for model in sys.argv[1:]:
        res, ok, okr, t_all = [], 0, 0, time.time()
        for tid, lang, spec, test in TASKS:
            fixed = False
            try:
                code, dt, ntok = ask(model, lang, spec)
                passed, err = check(lang, code, test)
                if not passed and REPAIR:
                    code2, dt2, _ = ask(model, lang, spec, code, err)
                    dt += dt2
                    fixed, err2 = check(lang, code2, test)
                    if fixed:
                        code = code2
                    else:
                        err = err2
            except Exception as e:  # noqa: BLE001
                code, dt, ntok, passed, err = "", 0, None, False, [repr(e)]
            ok += passed
            okr += passed or fixed
            res.append({"task": tid, "pass": passed, "pass_after_repair": passed or fixed, "s": round(dt, 1),
                        "tokens": ntok, "err": [] if passed or fixed else err, "code": code})
            tag = "PASS" if passed else ("FIXED" if fixed else "FAIL")
            print(f"{model:10s} {tid:14s} {tag:5s} {dt:6.1f}s {'' if passed or fixed else ' | '.join(err[-3:])[:160]}", flush=True)
        total = time.time() - t_all
        langs = {l: sum(r["pass"] for r, (_, ll, _, _) in zip(res, TASKS) if ll == l) for l in RULES}
        print(f"== {model}: pass@1 {ok}/{len(TASKS)}, after 1 repair {okr}/{len(TASKS)} {langs} in {total:.0f}s", flush=True)
        json.dump({"model": model, "score": ok, "score_repair": okr, "n": len(TASKS), "by_lang": langs, "wall_s": round(total), "results": res},
                  open(f"{HERE}/results/{model}.json", "w"), indent=1, ensure_ascii=False)


if __name__ == "__main__":
    main()
