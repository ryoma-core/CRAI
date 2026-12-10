#!/usr/bin/env python3
"""Authenticated ComfyUI API adapter for CRAI Image Intelligence."""
from __future__ import annotations
import hashlib, json, os, secrets, time, urllib.error, urllib.parse, urllib.request, uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

MAX_REQUEST_BYTES = 64 * 1024
MAX_OUTPUT_BYTES = 128 * 1024 * 1024
KINDS = {
 "concept_art":"Create polished concept art or a clean visual reference. No lettering, captions, signatures, or watermarks.",
 "texture_base_color":"Create a seamless game PBR base-color texture, flat material scan, no lighting, shadows, highlights, perspective, objects, text, or border.",
 "texture_normal":"Create a tangent-space normal map texture encoded as RGB normal data, predominantly blue for flat areas. No lighting, shadows, text, or border.",
 "texture_roughness":"Create a grayscale roughness data map. White means rough and black means smooth. No lighting, shadows, text, or border.",
 "texture_metallic":"Create a grayscale metallic data map. White means metallic and black means non-metallic. No lighting, shadows, text, or border.",
 "texture_ao":"Create a grayscale ambient-occlusion data map. White means unoccluded and black means occluded. No lighting, shadows, text, or border.",
}
def env(name, default=None):
 value=os.environ.get(name,default)
 if value is None or not str(value).strip(): raise RuntimeError(name+" is required")
 return str(value).strip()
def workflow_sha256(path):
 with open(path,"rb") as handle: return hashlib.sha256(handle.read()).hexdigest()

def read_json(url, timeout=20):
 req=urllib.request.Request(url,headers={"Accept":"application/json"})
 with urllib.request.urlopen(req,timeout=timeout) as response: return json.loads(response.read(4*1024*1024).decode("utf-8"))
def post_json(url,payload,timeout=30):
 req=urllib.request.Request(url,data=json.dumps(payload).encode(),headers={"Content-Type":"application/json"})
 with urllib.request.urlopen(req,timeout=timeout) as response: return json.loads(response.read(4*1024*1024).decode("utf-8"))
def patch_node(workflow,node_id,field,value):
 node=workflow.get(node_id)
 if not isinstance(node,dict) or not isinstance(node.get("inputs"),dict): raise RuntimeError("Missing workflow node for "+field+": "+node_id)
 if field not in node["inputs"]: raise RuntimeError("Workflow node "+node_id+" has no input "+field)
 node["inputs"][field]=value
class Handler(BaseHTTPRequestHandler):
 server_version="CRAI-Image-Provider/1"
 def send_json(self,status,payload):
  data=json.dumps(payload).encode(); self.send_response(status); self.send_header("Content-Type","application/json"); self.send_header("Content-Length",str(len(data))); self.end_headers(); self.wfile.write(data)
 def authorized(self): return secrets.compare_digest(self.headers.get("X-CRAI-Provider-Token",""),self.server.token)
 def do_GET(self):
  if self.path!="/health": self.send_json(404,{"error":"not_found"}); return
  if not self.authorized(): self.send_json(401,{"error":"unauthorized"}); return
  try:
   read_json(self.server.comfy_url+"/system_stats",5)
   ready=self.server.workflow_path.is_file()
   digest=workflow_sha256(self.server.workflow_path) if ready else ""
  except Exception:
   ready=False; digest=""
  self.send_json(200 if ready else 503,{"ready":ready,"model":self.server.model,"provider":"comfyui","workflow_configured":self.server.workflow_path.is_file(),"workflow_sha256":digest})
 def do_POST(self):
  if self.path!="/generate": self.send_json(404,{"error":"not_found"}); return
  if not self.authorized(): self.send_json(401,{"error":"unauthorized"}); return
  try:
   length=int(self.headers.get("Content-Length","0"))
   if length<=0 or length>MAX_REQUEST_BYTES: raise ValueError("Request body must be 1-64 KiB")
   p=json.loads(self.rfile.read(length).decode("utf-8")); prompt=p.get("prompt"); negative=p.get("negative_prompt",""); kind=p.get("image_kind"); resolution=p.get("resolution"); seed=p.get("seed")
   if not isinstance(prompt,str) or not prompt.strip() or len(prompt)>16000: raise ValueError("Invalid prompt")
   if not isinstance(negative,str) or len(negative)>4000: raise ValueError("Invalid negative_prompt")
   if kind not in KINDS: raise ValueError("Unsupported image_kind")
   if resolution not in (512,768,1024): raise ValueError("Unsupported resolution")
   if not isinstance(seed,int) or seed<0 or seed>0x7FFFFFFFFFFFFFFF: raise ValueError("Invalid seed")
   workflow_bytes=self.server.workflow_path.read_bytes()
   workflow_digest=hashlib.sha256(workflow_bytes).hexdigest()
   workflow=json.loads(workflow_bytes.decode("utf-8"))
   if not isinstance(workflow,dict) or not 1<=len(workflow)<=500: raise ValueError("Invalid ComfyUI API workflow")
   patch_node(workflow,env("CRAI_COMFYUI_POSITIVE_NODE"),"text",prompt.strip()+"\n\n"+KINDS[kind])
   patch_node(workflow,env("CRAI_COMFYUI_NEGATIVE_NODE"),"text",negative)
   latent=env("CRAI_COMFYUI_LATENT_NODE"); patch_node(workflow,latent,"width",resolution); patch_node(workflow,latent,"height",resolution)
   sampler=workflow.get(env("CRAI_COMFYUI_SAMPLER_NODE"))
   if not isinstance(sampler,dict) or not isinstance(sampler.get("inputs"),dict): raise RuntimeError("Invalid sampler node")
   seed_field="noise_seed" if "noise_seed" in sampler["inputs"] else "seed"
   if seed_field not in sampler["inputs"]: raise RuntimeError("Sampler node must expose noise_seed or seed")
   sampler["inputs"][seed_field]=seed
   queued=post_json(self.server.comfy_url+"/prompt",{"prompt":workflow,"client_id":str(uuid.uuid4())}); prompt_id=queued.get("prompt_id")
   if not isinstance(prompt_id,str) or not prompt_id: raise RuntimeError("ComfyUI returned no prompt_id")
   deadline=time.monotonic()+self.server.timeout_seconds; output_images=None
   while time.monotonic()<deadline:
    history=read_json(self.server.comfy_url+"/history/"+urllib.parse.quote(prompt_id))
    record=history.get(prompt_id,{})
    images=record.get("outputs",{}).get(env("CRAI_COMFYUI_OUTPUT_NODE"),{}).get("images",[])
    if images: output_images=images; break
    if record.get("status",{}).get("status_str")=="error": raise RuntimeError("ComfyUI workflow execution failed")
    time.sleep(1.5)
   if not output_images: raise TimeoutError("ComfyUI timed out or returned no image")
   info=output_images[0]; query=urllib.parse.urlencode({"filename":info["filename"],"subfolder":info.get("subfolder",""),"type":info.get("type","output")})
   with urllib.request.urlopen(self.server.comfy_url+"/view?"+query,timeout=60) as response: image=response.read(MAX_OUTPUT_BYTES+1)
   if len(image)>MAX_OUTPUT_BYTES or not image.startswith(b"\x89PNG\r\n\x1a\n"): raise RuntimeError("ComfyUI output is not a bounded PNG")
   self.send_response(200); self.send_header("Content-Type","image/png"); self.send_header("Content-Length",str(len(image))); self.send_header("X-CRAI-Model",self.server.model); self.send_header("X-CRAI-Seed",str(seed)); self.send_header("X-CRAI-Workflow-SHA256",workflow_digest); self.end_headers(); self.wfile.write(image)
  except (ValueError,KeyError,TypeError) as error: self.send_json(400,{"error":str(error)})
  except urllib.error.HTTPError as error: self.send_json(502,{"error":"ComfyUI HTTP "+str(error.code)})
  except Exception as error: self.send_json(502,{"error":str(error)[:1000]})
 def log_message(self,fmt,*args): print("[CRAI-IMAGE] "+fmt%args)
def main():
 host=env("CRAI_IMAGE_HOST","127.0.0.1")
 if host not in ("127.0.0.1","::1","localhost") and os.environ.get("CRAI_IMAGE_ALLOW_REMOTE")!="1": raise RuntimeError("Remote bind requires CRAI_IMAGE_ALLOW_REMOTE=1 and a protected network boundary")
 token=env("CRAI_IMAGE_PROVIDER_TOKEN")
 if not 32<=len(token)<=256: raise RuntimeError("Provider token must contain 32-256 characters")
 workflow=Path(env("CRAI_IMAGE_WORKFLOW_PATH")).expanduser().resolve()
 if not workflow.is_file() or workflow.stat().st_size>2*1024*1024: raise RuntimeError("Workflow path must be a file no larger than 2 MiB")
 comfy=env("CRAI_COMFYUI_URL","http://127.0.0.1:8188").rstrip("/")
 if not (comfy.startswith("http://127.0.0.1:") or comfy.startswith("http://localhost:") or comfy.startswith("https://")): raise RuntimeError("ComfyUI URL must use loopback HTTP or HTTPS")
 server=ThreadingHTTPServer((host,int(env("CRAI_IMAGE_PORT","8091"))),Handler)
 server.token=token; server.workflow_path=workflow; server.comfy_url=comfy; server.model=env("CRAI_IMAGE_MODEL","comfyui-workflow")
 server.timeout_seconds=int(env("CRAI_IMAGE_TIMEOUT_SECONDS","900"))
 if not 60<=server.timeout_seconds<=1800: raise RuntimeError("Timeout must be 60-1800 seconds")
 print("CRAI Image Intelligence listening on "+host+":"+str(server.server_port)); server.serve_forever()
if __name__=="__main__": main()
