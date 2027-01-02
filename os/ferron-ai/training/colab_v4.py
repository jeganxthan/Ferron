"""Train v4 on a dedicated Colab T4. Run again with --watch after a connection loss."""
import argparse
import base64
import getpass
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
import zipfile

ROOT = Path(__file__).resolve().parent
SESSION = "ferronv4"
OUT = Path.home() / "Downloads" / "ferron-adapter-v4.zip"


def colab(action, *args, **kwargs):
    return subprocess.run(["colab", action, "-s", SESSION, *args], check=True, **kwargs)


def execute(code, capture=False):
    result = colab("exec", "--timeout", "600", input=code, text=True, stdout=subprocess.PIPE if capture else None)
    return result.stdout


def bundle(path):
    from v4 import generate
    files = {"train_functiongemma.py": (ROOT / "train_functiongemma.py").read_text()}
    generate(files)
    files["fast_v4.py"] = (ROOT / "fast_v4.py").read_text()
    from trainer_v4 import fast
    src = fast(files["train_functiongemma.py"].replace("ferron-adapter", "ferron-adapter-v4"))
    # Publish only closed archives. Each epoch gets an immutable download.
    src = src.replace('shutil.make_archive(str(out), "zip", out)',
                      'shutil.make_archive(str(out), "zip", out)\n        out.with_suffix(".zip").replace(ROOT/f"epoch-{epoch}.zip")')
    src = src.replace('print("Checkpoint ready:", str(out)+".zip")','print("Checkpoint ready:", epoch)')
    compile(src, "train_functiongemma.py", "exec")
    files["train_functiongemma.py"] = src
    with zipfile.ZipFile(path, "w", zipfile.ZIP_DEFLATED) as archive:
        for name, data in files.items():
            archive.writestr(name, data)


SETUP = """
import sys, subprocess, zipfile
from pathlib import Path
work = Path('/content/ferron-v4-cli')
work.mkdir(exist_ok=True)
assert not (work/'train.log').exists(), 'Existing run. Use --watch.'
subprocess.run(['nvidia-smi','--query-gpu=name','--format=csv'], check=True)
with zipfile.ZipFile('/content/ferron-training.zip') as z:
    z.extractall(work)
subprocess.run([sys.executable,'-m','pip','install','-q','transformers==4.57.6','peft==0.18.1','accelerate==1.12.0','sentencepiece'],check=True)
from cryptography.hazmat.primitives.asymmetric import rsa
from cryptography.hazmat.primitives import serialization
_ferron_key = rsa.generate_private_key(public_exponent=65537,key_size=2048)
print(_ferron_key.public_key().public_bytes(serialization.Encoding.PEM,serialization.PublicFormat.SubjectPublicKeyInfo).decode())
"""

START = """
import base64, os
from cryptography.hazmat.primitives.asymmetric import padding
from cryptography.hazmat.primitives import hashes
def _launch(key):
    secret = key.decrypt(base64.b64decode('CIPHERTEXT'), padding.OAEP(mgf=padding.MGF1(hashes.SHA256()),algorithm=hashes.SHA256(),label=None))
    with (work/'train.log').open('xb') as log:
        subprocess.Popen(['sh','-c','python -u train_functiongemma.py; echo $? > exit.tmp; mv exit.tmp exit.status'],
            cwd=work, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT,
            env=dict(os.environ, HF_TOKEN=secret.decode()), start_new_session=True)
_launch(_ferron_key)
del _ferron_key
"""

POLL = """
from pathlib import Path
w=Path('/content/ferron-v4-cli')
s=w/'exit.status'
print('STATUS='+ (s.read_text().strip() if s.exists() else 'running'))
print('EPOCHS='+str(len(list(w.glob('epoch-*.zip')))))
print('\\n'.join((w/'train.log').read_text(errors='replace').splitlines()[-4:]))
"""


def watch():
    OUT.parent.mkdir(exist_ok=True)
    saved = 0
    while True:
        status = execute(POLL, True)
        print(status, flush=True)
        state = status.split("STATUS=")[1].splitlines()[0]
        count = int(status.split("EPOCHS=")[1].splitlines()[0])
        while count > saved:
            epoch = saved + 1
            temp = OUT.with_suffix(".partial.zip")
            temp.unlink(missing_ok=True)
            colab("download", f"content/ferron-v4-cli/epoch-{epoch}.zip", str(temp))
            with zipfile.ZipFile(temp) as archive:
                if archive.testzip() or not {"adapter_model.safetensors","evaluation.json","prompt-v4.txt","interface.json"} <= set(archive.namelist()):
                    raise RuntimeError("Invalid checkpoint")
                report = json.loads(archive.read("evaluation.json"))
                print("Best epoch:", report["best_epoch"])
            temp.replace(OUT)
            saved = epoch
        if state != "running":
            colab("download", "content/ferron-v4-cli/train.log", str(OUT.with_suffix(".log")))
            if state != "0" or saved != 3:
                raise SystemExit("Training failed. See " + str(OUT.with_suffix(".log")))
            print("Verified", OUT)
            colab("stop")
            return
        time.sleep(40)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--watch", action="store_true")
    parser.add_argument("--check", action="store_true")
    parser.add_argument("--existing", action="store_true", help="Use an already allocated ferronv4 session")
    args = parser.parse_args()
    if args.watch:
        return watch()
    with tempfile.TemporaryDirectory() as tmp:
        archive = Path(tmp)/"training.zip"
        bundle(archive)
        if args.check:
            for code in (SETUP, START, POLL):
                compile(code, "remote", "exec")
            return
        if not args.existing:
            colab("new", "--gpu", "T4")
        colab("upload", str(archive), "content/ferron-training.zip")
        public = execute(SETUP, True)
        # CLI history records submitted code and --env values. Send only ciphertext.
        pem = Path(tmp)/"key.pem"
        pem.write_text(public[public.index("-----BEGIN PUBLIC KEY-----"):public.index("-----END PUBLIC KEY-----")+24])
        token = os.getenv("HF_TOKEN") or getpass.getpass("Hugging Face read token for FunctionGemma: ").strip()
        if not token:
            raise SystemExit("Missing token. Release the VM with colab stop -s ferronv4")
        encrypted = subprocess.check_output(["openssl","pkeyutl","-encrypt","-pubin","-inkey",str(pem),
            "-pkeyopt","rsa_padding_mode:oaep","-pkeyopt","rsa_oaep_md:sha256","-pkeyopt","rsa_mgf1_md:sha256"],input=token.encode())
        execute(START.replace("CIPHERTEXT",base64.b64encode(encrypted).decode()))
    watch()


if __name__ == "__main__":
    main()
