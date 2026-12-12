import json, sys, time, urllib.request

MODE = sys.argv[1] if len(sys.argv) > 1 else "with"
BASE = "http://127.0.0.1:8081/v1" if MODE == "with" else "http://127.0.0.1:8080/v1"
LABEL = "WITH SpecMux (:8081)" if MODE == "with" else "WITHOUT SpecMux (Direct :8080)"

with urllib.request.urlopen(f"{BASE}/models", timeout=5) as r:
    model = json.loads(r.read().decode("utf-8"))["data"][0]["id"]

prompt = "Write a ```python script with a syntax error on line 4 (missing colon in def process_data()) followed by 35 lines of code."
print(f"=== {LABEL} ===")
print(f"Prompt: {prompt}\n")

payload = {
    "model": model,
    "messages": [{"role": "user", "content": prompt}],
    "max_tokens": 450,
    "temperature": 0.2,
    "reasoning_effort": "none",
    "chat_template_kwargs": {"enable_thinking": False},
    "stream": True,
}
req = urllib.request.Request(
    f"{BASE}/chat/completions",
    data=json.dumps(payload).encode("utf-8"),
    headers={"Content-Type": "application/json", "Authorization": "Bearer local"},
)

t0 = time.perf_counter()
with urllib.request.urlopen(req, timeout=120) as resp:
    for raw in resp:
        line = raw.decode("utf-8", errors="replace").strip()
        if not line.startswith("data: ") or line == "data: [DONE]":
            continue
        chunk = json.loads(line[6:])
        c = chunk["choices"][0]["delta"].get("content")
        if c:
            sys.stdout.write(c)
            sys.stdout.flush()

print(f"\n\n[Finished in {time.perf_counter() - t0:.2f}s]")