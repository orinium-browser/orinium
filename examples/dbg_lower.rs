fn run(src: &str, expr: &str) -> String {
    let mut e = pixi_byte::JSEngine::new();
    let full = format!(
        "let out; {src} ({expr}).then(function(v){{ out = v; }}, function(e){{ out = 'REJ:' + e; }});"
    );
    match e.eval(&full) {
        Ok(_) => {
            let _ = e.run_jobs();
            format!("{:?}", e.eval("out").unwrap())
        }
        Err(err) => format!("ERR {err}"),
    }
}
fn main() {
    let cases: &[(&str, &str, &str)] = &[(
        "async function f(I){ for(let t of I){ let n=await Promise.resolve(t); if(n===2) break; } return ==;",
        "f([1,2,3])",
        "99",
    )];
    let _ = cases;
    let all: &[(&str, &str, &str)] = &[
        // braced for-of await + break (the y onRequest shape)
        (
            "async function f(I){ let s=''; for(const t of I){ let n=await Promise.resolve(t); if(n==='x'){ s+='B'; break; } s+=t; } return s; }",
            "f(['a','x','b'])",
            "aB",
        ),
        // for-of await + braced break early
        (
            "async function f(I){ let s=0; for(let t of I){ let n=await Promise.resolve(t); if(n===2){ break; } s+=n; } return s; }",
            "f([1,2,3])",
            "1",
        ),
        // for-of await + continue (braced)
        (
            "async function f(I){ let s=0; for(let t of I){ s+=await Promise.resolve(t); if(t===2){ continue; } s+=100; } return s; }",
            "f([1,2,3])",
            "206",
        ),
        // for-of await + unbraced break
        (
            "async function f(I){ let s=0; for(let t of I){ let n=await Promise.resolve(t); if(n===2) break; s+=n; } return s; }",
            "f([1,2,3])",
            "1",
        ),
        // for-of await + unbraced continue
        (
            "async function f(I){ let s=0; for(let t of I){ s+=await Promise.resolve(t); if(t===2) continue; s+=100; } return s; }",
            "f([1,2,3])",
            "206",
        ),
        // for await header await? (for header await in update position)
        (
            "async function f(){ let s=0; for(let i=0;i<3;i+=await Promise.resolve(1)){ s+=i; } return s; }",
            "f()",
            "3",
        ),
        // classic for await in body + break (braced)
        (
            "async function f(){ let s=0; for(let i=0;i<5;i++){ s+=await Promise.resolve(i); if(i===2){ break; } } return s; }",
            "f()",
            "3",
        ),
        // classic for await in body + continue (unbraced)
        (
            "async function f(){ let s=0; for(let i=0;i<3;i++){ s+=await Promise.resolve(i); if(i===1) continue; s+=10; } return s; }",
            "f()",
            "32",
        ),
        // while await in body + break/continue
        (
            "async function f(){ let s=0,i=0; while(i<4){ s+=await Promise.resolve(i); if(i===1){ i++; continue; } if(i===3){ break; } i++; } return s; }",
            "f()",
            "2",
        ),
        // while cond await + break in body
        (
            "async function f(){ let s=0,i=0; while(await Promise.resolve(i<3)){ s+=i; if(i===1){ break; } i++; } return s; }",
            "f()",
            "1",
        ),
        // try/catch await in try + break in loop body (tier1 needs if-lowered try?)
        (
            "async function f(){ let s=0; for(let i=0;i<3;i++){ try{ s+=await Promise.resolve(i); }catch(e){ s+=100; } if(i===1){ break; } } return s; }",
            "f()",
            "1",
        ),
        // try/catch with await in catch + break after try inside loop
        (
            "async function f(){ let s=0; for(let i=0;i<3;i++){ try{ throw i; }catch(e){ s+=await Promise.resolve(e); } if(i===1){ break; } } return s; }",
            "f()",
            "1",
        ),
        // if await in branch with break inside inner loop (should still work / no regression)
        (
            "async function f(c){ if(c){ let s=0; for(let i=0;i<3;i++){ s+=await Promise.resolve(i); if(i===1) break; } return s; } return 9; }",
            "f(true)",
            "1",
        ),
        (
            "async function f(c){ if(c){ let s=0; for(let i=0;i<3;i++){ s+=await Promise.resolve(i); if(i===1) break; } return s; } return 9; }",
            "f(false)",
            "9",
        ),
        // inner return inside if (known limitation guard): expect 6 both ways if guarded
        (
            "async function f(c){ if(c){ return await Promise.resolve(5); } return 6; }",
            "f(true)",
            "5",
        ),
        (
            "async function f(c){ if(c){ return await Promise.resolve(5); } return 6; }",
            "f(false)",
            "6",
        ),
    ];
    for (src, call, want) in all {
        let low = pixi_byte::lower_async_unchecked_for_test(src);
        let got = run(src, call);
        let ok = got.contains(want) && !got.starts_with("ERR") && !got.starts_with("REJ");
        println!(
            "{} want={} got={} call={}",
            if ok { "PASS" } else { "FAIL" },
            want,
            got,
            call
        );
        println!("  SRC: {src}");
        println!("  LOW: {low}");
    }
    // Real y from the mirror, if present.
    if let Ok(src) = std::fs::read_to_string("/tmp/mirror2/_app/immutable/chunks/DSLF85L_.js") {
        if let Some(i) = src.find("async function y") {
            let open = src[i..].find('{').unwrap() + i;
            let mut d = 0i32;
            let mut end = open;
            for (off, c) in src[open..].char_indices() {
                match c {
                    '{' => d += 1,
                    '}' => {
                        d -= 1;
                        if d == 0 {
                            end = open + off;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let ysrc = &src[i..=end];
            let out = pixi_byte::lower_async_unchecked_for_test(ysrc);
            std::fs::write("/tmp/y_lowered.js", &out).unwrap();
            println!(
                "Y awaits_in={} awaits_out={} len={}",
                ysrc.matches("await ").count(),
                out.matches("await ").count(),
                out.len()
            );
        }
    }
}
