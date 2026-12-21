#!/usr/bin/env bash
# 大量トラックの曲の素材 (16 秒 × 8 本、48 kHz) を ffmpeg で合成する。
#   stress_wavs.sh <出力フォルダ>
set -euo pipefail
cd "${1:?usage: stress_wavs.sh <dir>}"
D=16
gen() { ffmpeg -v error -y -f lavfi -i "aevalsrc=$2:s=48000:d=$D" "${@:3}" "$1.wav"; }
gen m0_chords "0.2*(sin(2*PI*262*t)+sin(2*PI*330*t)+sin(2*PI*392*t))*(0.6+0.4*sin(2*PI*0.5*t))|0.2*(sin(2*PI*196*t)+sin(2*PI*247*t)+sin(2*PI*294*t))*(0.6+0.4*cos(2*PI*0.5*t))" -ac 2
gen m1_kick "0.9*sin(2*PI*(45+90*exp(-30*mod(t\,0.5)))*t)*exp(-7*mod(t\,0.5))" -ac 1
gen m2_hat "0.5*(random(0)*2-1)*exp(-35*mod(t\,0.25))" -ac 1
gen m3_snare "0.7*(random(0)*2-1)*exp(-14*mod(t+0.5\,1))+0.4*sin(2*PI*190*t)*exp(-20*mod(t+0.5\,1))" -ac 1
gen m4_bass "0.6*sin(2*PI*(55*pow(2\,floor(mod(t*2\,8))/12*3))*t)*(1-0.6*mod(t*2\,1))" -ac 1
gen m5_pad "0.25*(sin(2*PI*220*t)+sin(2*PI*277*t)+sin(2*PI*330*t))*(0.6+0.4*sin(2*PI*0.25*t))" -ac 1
gen m6_sweep "0.5*sin(2*PI*(200+1800*mod(t/4\,1))*t)*(0.5+0.5*sin(2*PI*2*t))" -ac 1
gen m7_arp "0.4*sgn(sin(2*PI*(440*pow(2\,mod(floor(t*8)*5\,12)/12))*t))*exp(-10*mod(t\,0.125))" -ac 1
