#!/usr/bin/env python3
"""Offline-only UAC2 descriptor, software FIFO and optional real-WCH-core checks."""
import argparse
import hashlib
import struct
import subprocess
import tempfile
from pathlib import Path

import build_profile as profile
from test_profile import STUB

HERE=Path(__file__).resolve().parent
FW=profile.ROOT/"firmware/ch32v407"

def run(args):
    return subprocess.run(args,check=True,stdout=subprocess.PIPE,text=True).stdout

def check_layout(values, packet, port):
    assert len(values)==int.from_bytes(values[2:4],"little")
    current=None;interfaces={};i=9
    while i<len(values):
        n=values[i];assert n>=2 and i+n<=len(values)
        d=values[i:i+n];i+=n
        if d[1]==4:
            current=d[2],d[3];assert current not in interfaces;interfaces[current]=[d]
        elif current:interfaces[current].append(d)
    config=interfaces
    if port==0:
        desc,ep=config[5,0];assert desc[5:8]==bytes([255,0x57,1]) and ep[2:4]==b'\x06\x02'
        assert int.from_bytes(ep[4:6],"little")==packet
        assert len(config)==values[4]==6
        return
    assert values[4]==8 and len(config)==9
    files=config[7,0];assert files[0][5:8]==bytes([255,0x57,2])
    assert [e[2] for e in files[1:]]==[5,0x85]
    assert all(e[3]==2 and int.from_bytes(e[4:6],"little")==packet for e in files[1:])
    assert config[3,0][0][5:8]==bytes([1,1,32])
    hdr,clock,it,ot=config[3,0][1:]
    assert hdr[6]==sum(map(len,[hdr,clock,it,ot]))==46
    assert clock[3:6]==bytes([16,5,1]) and it[7]==16 and ot[7:9]==bytes([1,16])
    assert config[2,0][-1][1]==11 and config[2,0][-1][7]==7  # IAD iFunction
    assert config[3,0][0][8]==it[-1]==ot[-1]==7
    assert len(config[4,0])==1 and config[4,0][0][4]==0
    ep=config[4,1][-2];assert ep[2:]==bytes([0x84,0x0d,96,0,4 if packet==512 else 1])
    endpoints=[d[2] for group in config.values() for d in group[1:] if d[1]==5]
    assert len(endpoints)==len(set(endpoints)) and {0x81,0x82,0x83,0x86,0x87}<=set(endpoints)
    for idx in [0,1,2,6]:assert config[idx,0][0][5]==3
    assert config[5,0][0][5:8]==bytes([8,6,0x50])

def contention(work):
    streams=[]
    for source in range(2):
        path=work/f"stream-{source}.bin"
        streams.append(path)
        with path.open("wb") as file:
            for seq in range(16384):
                header=struct.pack("<4sIB3xQ16sQI",b"WKS5",512,1,17,bytes([source+1])*16,seq*432,432)
                seed=hashlib.sha256(struct.pack("<II",source,seq)).digest()
                body=(seed*14)[:432]
                file.write(header+hashlib.sha256(header+body).digest()+body)
    exe=work/"contention"
    wire=profile.ROOT/"firmware/main"
    run(["clang","-std=c11","-O2","-DWK_CH32_CROSS_PLATFORM","-I",FW,"-I",wire,
         HERE/"test_microphone_contention.c",FW/"microphone.c",FW/"bridge.c",wire/"wire_protocol.c","-o",exe])
    print(run([exe,*streams]).strip())

def main():
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument("--sdk",type=Path)
    args=parser.parse_args()
    with tempfile.TemporaryDirectory() as tmp:
        work=Path(tmp)
        for tone in (False,True):
            exe=work/("tone" if tone else "pcm")
            run(["clang","-std=c11","-Wall","-Wextra","-Werror","-I",FW,
                 *(["-DWK_MIC_TEST_TONE"] if tone else []),HERE/"test_microphone.c",FW/"microphone.c","-o",exe])
            run([exe])
        contention(work)
        kwargs=dict(pointer_collections=True,absolute_mouse_logical=True,live_touch=True,native_format=True,
                    ram_setup=True,bulk_batch=True,bulk_profile=True,bulk_continuous_out=True,cross_platform=True)
        target=work/"variant";baseline=work/"baseline";profile.generate(target,**kwargs,usb_microphone=True)
        profile.generate(baseline,**kwargs)
        assert (baseline/"generated/windows_descriptors.c").read_bytes()==(target/"generated/windows_descriptors.c").read_bytes()
        (work/"usb_driver.h").write_text(STUB)
        src=work/"dump.c";src.write_text('''
#include <stdio.h>
#include "descriptors.h"
int mock_speed;static unsigned port;
unsigned wk407_port(usbd_handle_t *h){(void)h;return port;}
bool wk407_target_describing_windows(void){return false;}
int main(void){
 for(port=0;port<=1;port++)for(mock_speed=1;mock_speed<=2;mock_speed++)for(unsigned t=2;t<=7;t+=5){
 usb_req_t r={.wValue=t<<8,.wLength=512};void *b;size_t n;
 if(wk407_descriptor(NULL,&r,&b,&n))return 1;
 for(size_t i=0;i<n;i++)printf("%02x",((unsigned char *)b)[i]);puts("");}
 for(unsigned limit=2;limit<=64;limit*=2) {
   port=1;usb_req_t r={.wValue=0x0307,.wIndex=0x0409,.wLength=limit};void *b;size_t n;
   if(wk407_descriptor(NULL,&r,&b,&n))return 2;
   for(size_t i=0;i<n;i++)printf("%02x",((unsigned char *)b)[i]);puts("");
 }
 port=0;usb_req_t r={.wValue=0x0302,.wIndex=0x0409,.wLength=255};void *b;size_t n;
 if(wk407_descriptor(NULL,&r,&b,&n))return 3;
 for(size_t i=0;i<n;i++)printf("%02x",((unsigned char *)b)[i]);puts("");
 r.wValue=0x0307;if(!wk407_descriptor(NULL,&r,&b,&n))return 4;
 return 0;}
''')
        exe=work/"layout"
        run(["clang","-I",work,"-I",FW,"-I",profile.CORE/"include",src,target/"generated/descriptors.c",
             target/"generated/windows_descriptors.c","-o",exe])
        blobs=[bytes.fromhex(s) for s in run([exe]).splitlines()]
        for ix,blob in enumerate(blobs[:8]):
            check_layout(blob,512 if ix%4 in (1,2) else 64,ix//4)
        label="WiredKVM 麦克风".encode("utf-16le")
        full=bytes([len(label)+2,3])+label
        assert blobs[8:-1]==[full[:n] for n in (2,4,8,16,32,64)]
        assert blobs[-1][2:].decode("utf-16le")=="WiredKVM Petros V467 Host"
        if args.sdk:
            driver=args.sdk/profile.VENDOR/"usb_driver"
            core=work/"core.c"
            core.write_text(profile.microphone_module().patch_control_dispatch(
                (driver/"src/usbd_driver_core.c").read_text(),profile.once))
            # Do not shadow USB driver's real header with the layout stub.
            (work/"usb_driver.h").unlink()
            exe=work/"sdk"
            run(["clang","-std=c11","-I",driver/"include","-I",driver/"port","-I",FW,HERE/"test_microphone_sdk.c",
                 core,FW/"microphone.c","-o",exe]);print(run([exe]).strip())
    print("PCM, tone, HS/FS UAC2/other-speed descriptors, existing HID and Windows layout passed")
if __name__=="__main__":main()
