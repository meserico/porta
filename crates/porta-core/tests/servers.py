#!/usr/bin/env python3
"""Starts local FTP, FTPS, SFTP, SMB, WebDAV and S3 servers and runs tests/servers.rs against them.

Everything runs as the current user on high ports, inside a temporary folder.
Needs: sshd, smbd, and `pip install pyftpdlib pyopenssl wsgidav cheroot moto[server]`.
Servers whose program is missing are skipped and listed.
"""
import getpass, importlib.util, json, os, shutil, socket, subprocess, sys, tempfile, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
FTP = """
import sys
from pyftpdlib.authorizers import DummyAuthorizer
from pyftpdlib.handlers import FTPHandler, TLS_FTPHandler
from pyftpdlib.servers import FTPServer
port, root, cert = int(sys.argv[1]), sys.argv[2], sys.argv[3]
auth = DummyAuthorizer(); auth.add_user('u', 'p', root, perm='elradfmwMT')
Handler = TLS_FTPHandler if cert else FTPHandler
Handler.authorizer = auth
if cert: Handler.certfile = cert; Handler.tls_control_required = Handler.tls_data_required = True
FTPServer(('127.0.0.1', port), Handler).serve_forever()
"""


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def make_certificate(path):
    import datetime
    from cryptography import x509
    from cryptography.hazmat.primitives import hashes, serialization
    from cryptography.hazmat.primitives.asymmetric import ec
    key, now = ec.generate_private_key(ec.SECP256R1()), datetime.datetime.now(datetime.timezone.utc)
    name = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, "127.0.0.1")])
    cert = (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key()).serial_number(1)
            .not_valid_before(now).not_valid_after(now + datetime.timedelta(days=2)).sign(key, hashes.SHA256()))
    pem = serialization.Encoding.PEM
    Path(path).write_bytes(key.private_bytes(pem, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()) + cert.public_bytes(pem))


def main():
    procs, servers, skipped = [], [], []
    with tempfile.TemporaryDirectory(prefix="porta-servers-") as tmp:
        tmp = Path(tmp)

        def start(name, cmd, port, env=None, **profile):
            procs.append(subprocess.Popen(cmd, stdout=(tmp / f"{name}.log").open("w"), stderr=subprocess.STDOUT, env={**os.environ, **(env or {})}))
            servers.append({"Name": name, "Host": "127.0.0.1", "Port": port, **profile})

        def folder(name):
            (tmp / name).mkdir()
            return str(tmp / name)

        has = lambda m: importlib.util.find_spec(m) is not None
        cert = str(tmp / "cert.pem")
        if has("pyftpdlib"):
            make_certificate(cert)

        if has("pyftpdlib"):
            p = free_port()
            start("FTP", [sys.executable, "-c", FTP, str(p), folder("ftp"), ""], p, Protocol="Ftp", Username="u", Password="p")
            p = free_port()
            start("FTPS", [sys.executable, "-c", FTP, str(p), folder("ftps"), cert], p, Protocol="FtpTls", Username="u", Password="p", AcceptAnyCertificate=True)
        else:
            skipped += ["FTP", "FTPS"]

        if sshd := shutil.which("sshd") or (Path("/usr/sbin/sshd").exists() and "/usr/sbin/sshd"):
            p = free_port()
            for key in ("host", "user"):
                subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(tmp / key)], check=True)
            conf = tmp / "sshd_config"
            conf.write_text(f"Port {p}\nListenAddress 127.0.0.1\nHostKey {tmp}/host\nAuthorizedKeysFile {tmp}/user.pub\nPidFile {tmp}/sshd.pid\nStrictModes no\nUsePAM no\nSubsystem sftp internal-sftp\n")
            start("SFTP", [sshd, "-D", "-e", "-f", str(conf)], p, Protocol="Sftp", Username=getpass.getuser(), KeyFile=str(tmp / "user"), RootPath=folder("sftp"))
        else:
            skipped.append("SFTP")

        if shutil.which("smbd") and shutil.which("pdbedit"):
            p, state = free_port(), folder("smbstate")
            conf = tmp / "smb.conf"
            dirs = "".join(f"{k} = {state}\n" for k in ("private dir", "lock directory", "state directory", "cache directory", "pid directory", "ncalrpc dir"))
            conf.write_text(f"[global]\n{dirs}smb ports = {p}\nbind interfaces only = yes\ninterfaces = 127.0.0.1\nserver min protocol = SMB2\nlog file = {state}/log\n"
                            f"passdb backend = tdbsam:{state}/passdb.tdb\ndisable spoolss = yes\nload printers = no\n[share]\npath = {folder('smb')}\nread only = no\n")
            subprocess.run(["pdbedit", "-s", str(conf), "-a", "-t", "-u", getpass.getuser()], input="p\np\n", text=True, capture_output=True)
            start("SMB", ["smbd", "-F", "--no-process-group", "-s", str(conf)], p, Protocol="Smb", Username=getpass.getuser(), Password="p", Bucket="share")
        else:
            skipped.append("SMB")

        if has("wsgidav"):
            for name, digest in (("WebDAV", False), ("WebDAV digest", True)):
                p = free_port()
                conf = tmp / f"{p}.json"
                conf.write_text(json.dumps({"host": "127.0.0.1", "port": p, "provider_mapping": {"/dav": folder(f"dav{p}")}, "simple_dc": {"user_mapping": {"*": {"u": {"password": "p"}}}},
                                            "http_authenticator": {"accept_basic": not digest, "accept_digest": digest, "default_to_digest": digest}, "server": "cheroot"}))
                start(name, [sys.executable, "-m", "wsgidav.server.server_cli", "-c", str(conf)], p, Protocol="WebDav", Username="u", Password="p", Endpoint=f"http://127.0.0.1:{p}/dav")
        else:
            skipped.append("WebDAV")

        if has("moto") and has("flask"):
            p = free_port()
            start("S3", [sys.executable, "-m", "moto.server", "-p", str(p)], p, Protocol="AmazonS3", Username="k", Password="s", Bucket="bucket", Endpoint=f"http://127.0.0.1:{p}")
        else:
            skipped.append("S3")

        try:
            for s in servers:
                for _ in range(100):
                    with socket.socket() as c:
                        if c.connect_ex(("127.0.0.1", s["Port"])) == 0:
                            break
                    time.sleep(0.1)
                else:
                    sys.exit(f"{s['Name']} did not start:\n{(tmp / (s['Name'] + '.log')).read_text()[-2000:]}")
            if any(s["Name"] == "S3" for s in servers):
                import urllib.request
                urllib.request.urlopen(urllib.request.Request(servers[-1]["Endpoint"] + "/bucket", method="PUT"))
            print("Servers:", ", ".join(s["Name"] for s in servers), "| skipped:", ", ".join(skipped) or "none", flush=True)
            env = {**os.environ, "PORTA_TEST_SERVERS": json.dumps(servers), "XDG_CONFIG_HOME": folder("config")}
            code = subprocess.run(["cargo", "test", "-p", "porta-core", "--test", "servers", "--", "--ignored", "--nocapture"], env=env, cwd=HERE).returncode
            if code and "-v" in sys.argv:
                for s in servers:
                    print(f"== {s['Name']}\n{(tmp / (s['Name'] + '.log')).read_text()[-1500:]}")
            sys.exit(code)
        finally:
            for p in procs:
                p.terminate()
            for p in procs:
                p.wait()


if __name__ == "__main__":
    main()
