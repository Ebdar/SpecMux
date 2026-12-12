import http.client, json, time, urllib.request

DIRECT = "http://127.0.0.1:8080/v1"
SPECMUX = "http://127.0.0.1:8081/v1"

def get_model(base):
    with urllib.request.urlopen(f"{base}/models", timeout=5) as r:
        return json.loads(r.read().decode("utf-8"))["data"][0]["id"]

def run_stream(base, model, messages, max_tokens=450):
    t0 = time.perf_counter()
    payload = {
        "model": model,
        "messages": messages,
        "max_tokens": max_tokens,
        "temperature": 0.2,
        "reasoning_effort": "none",
        "chat_template_kwargs": {"enable_thinking": False},
        "stream": True,
    }
    req = urllib.request.Request(
        f"{base}/chat/completions",
        data=json.dumps(payload, ensure_ascii=False).encode("utf-8"),
        headers={"Content-Type": "application/json", "Authorization": "Bearer local"},
    )
    out = []
    with urllib.request.urlopen(req, timeout=120) as resp:
        for raw in resp:
            line = raw.decode("utf-8", errors="replace").strip()
            if not line.startswith("data: ") or line == "data: [DONE]":
                continue
            chunk = json.loads(line[6:])
            c = chunk["choices"][0]["delta"].get("content")
            if c:
                out.append(c)
    elapsed = time.perf_counter() - t0
    return elapsed, "".join(out)

def main():
    model = get_model(DIRECT)
    print(f"Benchmarking model: {model}\n")

    # 0. Trigger idle MoE-Warmup
    req_warm = urllib.request.Request(
        f"{SPECMUX}/specmux/warmup",
        data=json.dumps({"hint": "main.rs Cargo.toml tokio"}).encode("utf-8"),
        headers={"Content-Type": "application/json"},
    )
    urllib.request.urlopen(req_warm, timeout=2).read()
    time.sleep(0.5)

    # 1. Live AST Kill-Switch on broken Python code
    broken_prompt = [{
        "role": "user",
        "content": "Output ONLY a ```python code block with a syntax error on line 4 (missing colon in def broken_fn()) followed by 35 lines of code inside it."
    }]
    t_direct, _ = run_stream(DIRECT, model, broken_prompt, max_tokens=450)
    t_mux, _ = run_stream(SPECMUX, model, broken_prompt, max_tokens=450)
    print(f"[1] Live AST Kill-Switch (Broken Python):")
    print(f"    Direct (:8080):  {t_direct:.2f} s")
    print(f"    SpecMux (:8081): {t_mux:.2f} s  (Speedup: {t_direct / max(t_mux, 0.01):.2f}x)\n")

    # 2. KV-Mux duplicate tool output compression
    big_blob = "def helper():\n    return 42\n" * 150
    dup_msgs = [
        {"role": "system", "content": "You are a concise coding assistant."},
        {"role": "user", "content": "Read file a.py"},
        {"role": "tool", "tool_call_id": "1", "content": big_blob},
        {"role": "user", "content": "Read file a.py again"},
        {"role": "tool", "tool_call_id": "2", "content": big_blob},
        {"role": "user", "content": "Reply with OK only."},
    ]
    t_direct_kv, _ = run_stream(DIRECT, model, dup_msgs, max_tokens=16)
    t_mux_kv, _ = run_stream(SPECMUX, model, dup_msgs, max_tokens=16)
    print(f"[2] KV-Mux Context Deduplication:")
    print(f"    Direct (:8080):  {t_direct_kv:.2f} s")
    print(f"    SpecMux (:8081): {t_mux_kv:.2f} s  (Speedup: {t_direct_kv / max(t_mux_kv, 0.01):.2f}x)\n")

    # 3. RAM-Prefetch over persistent HTTP Keep-Alive connection
    conn = http.client.HTTPConnection("127.0.0.1", 8081, timeout=2)
    body = json.dumps({"path": "Cargo.toml"})
    headers = {"Content-Type": "application/json", "X-Workspace-Dir": r"D:\SpecMux"}

    conn.request("POST", "/v1/specmux/read", body=body, headers=headers)
    conn.getresponse().read()  # warm RAM cache

    t0_ram = time.perf_counter()
    for _ in range(50):
        conn.request("POST", "/v1/specmux/read", body=body, headers=headers)
        conn.getresponse().read()
    t_ram_ms = (time.perf_counter() - t0_ram) * 1000.0
    conn.close()
    print(f"[3] RAM-Prefetch 50x Keep-Alive Reads: {t_ram_ms:.2f} ms ({t_ram_ms / 50:.3f} ms/req)\n")

    with urllib.request.urlopen(f"{SPECMUX}/specmux/stats", timeout=3) as r:
        print("SpecMux Live Stats:", r.read().decode("utf-8"))

if __name__ == "__main__":
    main()