#!/usr/bin/env bash
set -euo pipefail
umask 077
export LC_ALL=C

usage() {
  cat <<'USAGE'
Usage: install.sh [--channel stable|hourly] [--json] --install-root DIRECTORY --bin-dir DIRECTORY
       install.sh --self-test

Install the latest published Vibeface release for this platform (default: stable).
Pass --json to emit one deterministic JSON result on stdout (or a JSON error on stderr).
No account, provider, node data, background service, or automatic update is configured.
Existing installations must use vibeface update apply instead.
USAGE
}

JSON_MODE=false
JSON_ERR_FD=''
JSON_ERROR_EMITTED=false

json_escape() {
  local input="$1" output="" i=0 len=${#1} ch ord esc
  local bs=$'\\' dq='"'
  while ((i < len)); do
    ch=${input:i:1}
    case "$ch" in
      "$bs") output+=$'\\\\' ;;
      "$dq") output+='\"' ;;
      $'\b') output+='\b' ;;
      $'\f') output+='\f' ;;
      $'\n') output+='\n' ;;
      $'\r') output+='\r' ;;
      $'\t') output+='\t' ;;
      [[:cntrl:]])
        printf -v ord '%d' "'$ch"
        printf -v esc '\\u%04x' "$ord"
        output+="$esc"
        ;;
      *) output+="$ch" ;;
    esac
    i=$((i + 1))
  done
  printf '%s' "$output"
}

sanitize_error_message() {
  local msg="$1"
  local url_userinfo_re='^(.*[a-zA-Z][a-zA-Z0-9+.-]*://)[^/@[:space:]]+@(.*)$'
  while [[ $msg =~ $url_userinfo_re ]]; do
    msg="${BASH_REMATCH[1]}${BASH_REMATCH[2]}"
  done
  printf '%s' "$msg"
}

classify_error() {
  local message="$1"
  case "$message" in
    'missing value for '*|'unknown argument:'*|'channel must be stable or hourly'|'Specify --install-root'*|'installation directories must be absolute paths'*|'--self-test does not accept'*)
      ERROR_CODE='invalid_arguments'
      ERROR_ACTION='Pass --install-root DIR --bin-dir DIR [--channel stable|hourly] [--json], or run with --help.'
      ;;
    'current already exists'*|'vibeface already exists in the bin directory'*|'installation appeared during download'*|'release directory already exists'*)
      ERROR_CODE='already_installed'
      ERROR_ACTION='Existing installation was preserved. Run vibeface update apply to update it, or choose an empty install_root and bin_dir.'
      ;;
    'another installer is active'*)
      ERROR_CODE='install_locked'
      ERROR_ACTION='Wait for the other installer process to finish, then retry.'
      ;;
    'installation directories must not be symbolic links'|'installation directories must not be the filesystem root')
      ERROR_CODE='unsafe_path'
      ERROR_ACTION='Use real non-symlink absolute directories for install_root and bin_dir.'
      ;;
    'supported platforms:'*)
      ERROR_CODE='unsupported_platform'
      ERROR_ACTION='Use a supported platform: macOS Apple Silicon, Linux x64/ARM64 glibc, or Windows x64 with scripts/install.ps1.'
      ;;
    'required installation tool not found:'*|'sha256sum or shasum is required')
      ERROR_CODE='missing_dependency'
      ERROR_ACTION='Install the required system tool and retry.'
      ;;
    'no published Stable release'*|'no published hourly release'*|'none of the 16 newest candidate releases is complete'*)
      ERROR_CODE='no_release'
      ERROR_ACTION='Retry later, or pass --channel hourly explicitly to install a preview release.'
      ;;
    *'transport failed'*|*'request failed with HTTP'*|'download failed'*|*'exceeds size limit'*)
      ERROR_CODE='download_failed'
      ERROR_ACTION='Check network access and GitHub API rate limits, then retry.'
      ;;
    'invalid '*|*'mismatch'*|'release lookup returned a different tag'|'release tag has no valid source commit'|'completion manifest'*|'release completion manifest'*|'checksum must name'*|'expanded archive exceeds'*|'archive contains'*|'cannot inspect archive members'|'package is missing'*|'unsafe file checksum path'|'duplicate file checksums'|'file checksum entries are not in canonical order'|'BUILD-INFO does not'*|'packaged CLI'*|'packaged Core'*|'cannot inspect package files')
      ERROR_CODE='integrity_error'
      ERROR_ACTION='Nothing was installed. Retry once; if verification still fails, do not bypass checks and inspect the published release.'
      ;;
    *)
      ERROR_CODE='install_failed'
      ERROR_ACTION='Check directory permissions and free disk space, then retry.'
      ;;
  esac
}

emit_json_error() {
  local raw="$1" sanitized payload
  local ERROR_CODE='' ERROR_ACTION=''
  sanitized=$(sanitize_error_message "$raw")
  classify_error "$sanitized"
  payload=$(printf '{"schema_version":1,"status":"error","error":{"code":"%s","message":"%s","action":"%s"}}' \
    "$(json_escape "$ERROR_CODE")" \
    "$(json_escape "$sanitized")" \
    "$(json_escape "$ERROR_ACTION")")
  JSON_ERROR_EMITTED=true
  if [[ $JSON_ERR_FD == 3 ]]; then
    printf '%s\n' "$payload" >&3
  else
    printf '%s\n' "$payload" >&2
  fi
}

emit_json_success() {
  local channel="$1" tag="$2" version="$3" target="$4" install_root="$5" bin_dir="$6" cli="$7"
  local help_text='No node data, background service, or shell settings were created or modified. Run vibeface init --json using the cli path above to initialize a Node, or run --help for available commands.'
  printf '{"schema_version":1,"status":"installed","channel":"%s","tag":"%s","version":"%s","target":"%s","install_root":"%s","bin_dir":"%s","cli":"%s","next_command":["%s","init","--json"],"help":"%s"}\n' \
    "$(json_escape "$channel")" \
    "$(json_escape "$tag")" \
    "$(json_escape "$version")" \
    "$(json_escape "$target")" \
    "$(json_escape "$install_root")" \
    "$(json_escape "$bin_dir")" \
    "$(json_escape "$cli")" \
    "$(json_escape "$cli")" \
    "$(json_escape "$help_text")"
}

fail() {
  local message="$*"
  if [[ ${JSON_MODE:-false} == true ]]; then
    emit_json_error "$message"
    exit 1
  fi
  printf 'Vibeface installer: %s\n' "$message" >&2
  exit 1
}

# BEGIN AUTO-16 GENERATED INSTALLER CONTRACTS
# Generated by scripts/generate-installer-contract.mjs; do not edit.
# Source: scripts/fixtures/release-contract.json + scripts/package-node-web.json
# Source projection SHA-256: 349d8c7477301121fed0333705eeaa9a9dd3d61344ef436766fff921a64479d5
readonly AUTO16_DATA_EPOCH='1'
readonly AUTO16_UPDATE_PROTOCOL='1'
readonly AUTO16_BUILD_FIELDS='version target source_commit update_protocol data_epoch core_version core_source_commit app_version app_source_commit'
readonly AUTO16_BUILD_NUMBER_FIELDS='update_protocol data_epoch'
readonly AUTO16_BUILD_FIELD_COUNT='9'
readonly AUTO16_NODE_REQUIRED_PATHS=('vibeface' 'vibeface-core' 'BUILD-INFO.json' 'README.md' 'RUNTIME-REQUIREMENTS.md' 'scripts/install-node-service.sh' 'docs/node.md' 'docs/releasing.md' 'web/_shell.html' 'web/index.html' 'web/_redirects' 'web/_headers' 'web/.vibeface-build.json' 'web/vibeface_secure.js' 'web/vibeface_secure_bg.wasm')
readonly AUTO16_TARGET_DARWIN_ARM64='aarch64-apple-darwin'
readonly AUTO16_TARGET_LINUX_X64='x86_64-unknown-linux-gnu'
readonly AUTO16_TARGET_LINUX_ARM64='aarch64-unknown-linux-gnu'
readonly AUTO16_PROGRAM_CLI='vibeface'
readonly AUTO16_PROGRAM_CORE='vibeface-core'
readonly AUTO16_GENERATOR_HASH='349d8c7477301121fed0333705eeaa9a9dd3d61344ef436766fff921a64479d5'
: "$AUTO16_GENERATOR_HASH"
# END AUTO-16 GENERATED INSTALLER CONTRACTS

# Release and build manifests both have closed JSON shapes.
read_manifest_fields() {
  LC_ALL=C awk -v mode="$2" -v page="${3:-0}" -v build_fields="$AUTO16_BUILD_FIELDS" -v build_numbers="$AUTO16_BUILD_NUMBER_FIELDS" '
    BEGIN {
      build_count=split(build_fields, names, " ")
      for (i=1; i<=build_count; i++) build_field[names[i]]=1
      numbers=split(build_numbers, names, " ")
      for (i=1; i<=numbers; i++) build_number[names[i]]=1
    }
    function error() { invalid=1; exit 1 }
    function allowed(context, name) {
      if (mode=="build") return context=="root" && (name in build_field)
      if (context=="root") return name ~ /^(app|version|tag|source_commit|channel|schema|assets|contracts|dependencies)$/
      if (context=="contracts") return name ~ /^(data_epoch|update_protocol)$/
      if (context=="dependencies") return name ~ /^(core|app)$/
      if (context=="core" || context=="app") return name ~ /^(tag|version|source_commit|manifest_sha256)$/
      if (context=="asset") return name ~ /^(name|size|sha256)$/
      return 0
    }
    function close_container(token, context, count) {
      if (!depth || (token=="}" ? kind[depth]!="{" : kind[depth]!="[")) error()
      if (state[depth]!="after" && state[depth]!="first") error()
      context=scope[depth]; count=fields[id[depth]]
      if ((context=="root" && count!=(mode=="build" ? build_count : 9)) || (context=="contracts" && count!=2) ||
          (context=="dependencies" && count!=2) || ((context=="core" || context=="app") && count!=4) ||
          (context=="asset" && count!=3) || (context=="assets" && !record)) error()
      depth--; if (!depth) closed=1
    }
    function consume(token, context, name, row, child, string_value, numeric) {
      if (closed) error()
      if (!depth) {
        if (started++ || token!="{") error()
        depth=1; kind[depth]="{"; scope[depth]="root"; id[depth]=page ".0"; state[depth]="first"
        return
      }
      context=scope[depth]; row=id[depth]
      if (token=="}" || token=="]") { close_container(token); return }
      if (token==",") {
        if (state[depth]!="after") error()
        state[depth]=(kind[depth]=="{" ? "key" : "value"); return
      }
      if (token==":") {
        if (state[depth]!="colon") error()
        state[depth]="value"; return
      }
      if (kind[depth]=="{" && (state[depth]=="first" || state[depth]=="key")) {
        if (token !~ /^"[a-z_][a-z0-9_]*"$/) error()
        name=substr(token,2,length(token)-2)
        if (!allowed(context,name) || seen[row SUBSEP name]++) error()
        key[depth]=name; fields[row]++; state[depth]="colon"; return
      }
      if (state[depth]!="value" && !(kind[depth]=="[" && state[depth]=="first")) error()
      name=key[depth]
      child=""
      if (context=="root" && name ~ /^(contracts|dependencies|assets)$/) {
        if (token!=(name=="assets" ? "[" : "{")) error()
        child=name
      } else if (context=="dependencies") {
        if (token!="{") error()
        child=name
      } else if (context=="assets") {
        if (token!="{") error()
        child="asset"
      } else {
        numeric=(mode=="build" ? (name in build_number) : (name ~ /^(schema|data_epoch|update_protocol|size)$/))
        if (numeric) {
          if (token !~ /^(0|[1-9][0-9]*)$/) error()
          string_value=token
        } else {
          if (token !~ /^"[a-zA-Z0-9._-]+"$/) error()
          string_value=substr(token,2,length(token)-2)
        }
        print row "\t" name "\t" string_value
      }
      state[depth]="after"
      if (child!="") {
        depth++; if (depth>4) error()
        kind[depth]=token; scope[depth]=child; state[depth]="first"
        id[depth]=page "." (child=="asset" ? ++record : child)
      }
    }
    {
      json=$0; position=1; size=length(json)
      while (position<=size) {
        char=substr(json,position,1)
        if (char ~ /[ \t\r]/) { position++; continue }
        start=position
        if (char=="\"") {
          escaped=0; position++
          while (position<=size) {
            char=substr(json,position,1)
            if (!escaped && char=="\"") break
            if (!escaped && char=="\\") escaped=1; else escaped=0
            position++
          }
          if (position>size) error()
          position++
        } else if (char ~ /[][{}:,]/) position++
        else while (position<=size && substr(json,position,1) !~ /[ \t\r]|[][{}:,]/) position++
        consume(substr(json,start,position-start))
      }
    }
    END { if (invalid || !started || depth || !closed) exit 1 }
  ' "$1"
}

# Parse only named fields; remote JSON is never evaluated as shell code.
json_fields() {
  if [[ $2 == completion || $2 == build ]]; then read_manifest_fields "$@"; return; fi
  LC_ALL=C awk -v mode="$2" -v page="${3:-0}" '
    function error() { invalid=1; exit 1 }
    function field(value, k) {
      k=key; key=""
      if (mode=="refs") {
        if (k!="ref") return
        if (seen[record SUBSEP k]++) error()
        if (value !~ /^"refs\/tags\/cli-v[a-zA-Z0-9._-]*"$/) return
        value="\"" substr(value,12); k="tag_name"
      }
      if (mode=="release" && k !~ /^(tag_name|draft|prerelease)$/) return
      if (!(k ~ /^(tag_name|draft|prerelease|sha|app|version|tag|channel|schema|name|size|sha256|target|source_commit|update_protocol|data_epoch|core_version|core_source_commit|app_version|app_source_commit)$/)) return
      record_key=record
      if (seen[record_key SUBSEP k]++) error()
      if (k ~ /^(draft|prerelease)$/ && value !~ /^(true|false)$/) error()
      if (k ~ /^(update_protocol|data_epoch|schema|size)$/ && value !~ /^(0|[1-9][0-9]*)$/) error()
      if (k !~ /^(draft|prerelease|update_protocol|data_epoch|schema|size)$/ && value !~ /^"/) error()
      if (value ~ /^"/) {
        value=substr(value,2,length(value)-2)
        if (value ~ /[^a-zA-Z0-9._-]/) error()
      }
      print page "." record_key "\t" k "\t" value
    }
    BEGIN { depth=0; record=0; expected=(mode=="refs" ? "[" : "{") }
    {
      json=$0
      position=1; size=length(json)
      while (position<=size) {
        char=substr(json,position,1)
        if (char ~ /[ \t\r\n]/) { position++; continue }
        start=position
        if (char=="\"") {
          escaped=0; position++
          while (position<=size) {
            char=substr(json,position,1)
            if (!escaped && char=="\"") break
            if (!escaped && char=="\\") escaped=1; else escaped=0
            position++
          }
          if (position>size) error()
          position++
        } else if (char ~ /[][{}:,]/) {
          position++
        } else {
          while (position<=size && substr(json,position,1) !~ /[ \t\r\n]|[][{}:,]/) position++
        }
        token=substr(json,start,position-start)
        if (token !~ /^"/ && token !~ /^(-?[0-9]+([.][0-9]+)?([eE][+-]?[0-9]+)?|true|false|null|[][{}:,])$/) error()
        if (closed) error()
        if (!started++) { if (token!=expected) error() }
        at=(mode=="refs" ? 2 : 1)
        if (key!="" && token!=":" && depth==at) field(token)
        if (token=="{" || token=="[") {
          if (depth==0 && closed) error()
          depth++; stack[depth]=token
          if (mode=="refs" && depth==2) { if (token!="{") error(); record++ }
          if (depth>64) error()
        } else if (token=="}" || token=="]") {
          if (depth<1 || (token=="}" ? stack[depth]!="{" : stack[depth]!="[")) error()
          depth--; if (!depth) closed=1
        } else if (token==":" && depth==at) {
          if (previous !~ /^"/) error()
          key=substr(previous,2,length(previous)-2)
        }
        previous=token
      }
    }
    END {
      if (invalid || !started || depth || !closed) exit 1
    }
  ' "$1"
}

select_release() {
  awk -F '\t' -v channel="$2" '
    function number(s) { return s ~ /^(0|[1-9][0-9]*)$/ && (length(s)<20 || (length(s)==20 && "x" s <= "x18446744073709551615")) }
    function date(s, y,m,d,days,leap) {
      if (s !~ /^[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]$/) return 0
      y=substr(s,1,4)+0; m=substr(s,5,2)+0; d=substr(s,7,2)+0
      leap=(y%4==0 && (y%100!=0 || y%400==0)); days=31
      if (m==4 || m==6 || m==9 || m==11) days=30
      if (m==2) days=28+leap
      return y>0 && m>=1 && m<=12 && d>=1 && d<=days
    }
    $2=="tag_name" { tags[$1]=$3 }
    END {
      for (i in tags) {
        tag=tags[i]
        if (substr(tag,1,5)!="cli-v") continue
        n=split(substr(tag,6),part,"-"); if (n!=(channel=="hourly" ? 2 : 1)) continue
        if (split(part[1],base,".")!=3 || !number(base[1]) || !number(base[2]) || !number(base[3])) continue
        stamp=0
        if (channel=="hourly") {
          if (split(part[2],hour,".")!=2 || hour[1]!="hourly" || length(hour[2])!=14 || !date(substr(hour[2],1,8))) continue
          if (substr(hour[2],9,6) !~ /^([01][0-9]|2[0-3])[0-5][0-9][0-5][0-9]$/) continue
          stamp=hour[2]
        }
        print base[1],base[2],base[3],stamp,tag
      }
    }
  ' "$1" | sort -k1,1n -k2,2n -k3,3n -k4,4n | awk '{print $5}' | {
    if [[ ${3:-} == all ]]; then cat; else tail -n 1; fi
  }
}

select_releases() {
  select_release "$1" "$2" all | awk '{line[NR]=$0} END {for(i=NR;i>0;i--) print line[i]}'
}

# Returns 1 only for HTTP 404; any other failure stops the installation.
fetch_optional() {
  local url="$1" destination="$2" limit="$3" label="$4" code
  code=$(curl --silent --show-error --location --proto '=https' --proto-redir '=https' --tlsv1.2 \
    --connect-timeout 15 --max-time 180 --max-filesize "$limit" -o "$destination" -w '%{http_code}' \
    --header 'Accept: application/vnd.github+json' --user-agent 'vibeface-installer' "$url") || fail "$label transport failed: $url"
  case "$code" in
    200) [[ $(wc -c < "$destination") -le $limit ]] || fail "$label exceeds size limit"; return 0 ;;
    404) return 1 ;;
    *) fail "$label request failed with HTTP $code" ;;
  esac
}

verify_completion() {
  local file="$1" tag="$2" version="$3" target="$4" archive="$5"
  json_fields "$file" completion > "$file.fields" || fail 'invalid release completion manifest JSON'
  awk -F '\t' -v tag="$tag" -v version="$version" -v target="$target" -v archive="$archive" -v expected_data_epoch="$AUTO16_DATA_EPOCH" -v expected_update_protocol="$AUTO16_UPDATE_PROTOCOL" '
    function hex(s,n) { return length(s)==n && s !~ /[^a-f0-9]/ }
    function number(s) { return s ~ /^(0|[1-9][0-9]*)$/ && (length(s)<20 || (length(s)==20 && "x" s <= "x18446744073709551615")) }
    function release_version(s, parts, base, count, stamp, y,m,d,days) {
      count=split(s,parts,"-")
      if (count>2 || split(parts[1],base,".")!=3 || !number(base[1]) || !number(base[2]) || !number(base[3])) return 0
      if (count==1) return 1
      if (parts[2] ~ /^rc\.[1-9][0-9]*$/) return number(substr(parts[2],4))
      if (parts[2] !~ /^hourly\.[0-9]+$/) return 0
      stamp=substr(parts[2],8); if (length(stamp)!=14) return 0
      y=substr(stamp,1,4)+0; m=substr(stamp,5,2)+0; d=substr(stamp,7,2)+0
      days=31; if (m==4 || m==6 || m==9 || m==11) days=30
      if (m==2) days=28+(y%4==0 && (y%100!=0 || y%400==0))
      return y>0 && m>=1 && m<=12 && d>=1 && d<=days && substr(stamp,9,2)+0<24 && substr(stamp,11,2)+0<60 && substr(stamp,13,2)+0<60
    }
    $1 ~ /\.0$/ { root[$2]=$3 }
    $1 ~ /\.contracts$/ { contracts[$2]=$3 }
    $1 ~ /\.core$/ { core[$2]=$3 }
    $1 ~ /\.app$/ { web[$2]=$3 }
    $2=="source_commit" && $1 ~ /\.0$/ {source=$3}
    $2=="name" {an[$1]=$3} $2=="size" {as[$1]=$3} $2=="sha256" {ah[$1]=$3}
    END {
      wanted=(tag ~ /-hourly\./ ? "hourly" : "stable")
      if (root["app"]!="cli" || root["schema"]!="1" || root["version"]!=version || root["tag"]!=tag ||
          tag!="cli-v" version || root["channel"]!=wanted || !hex(source,40) || !release_version(version)) exit 1
      if (contracts["data_epoch"]!=expected_data_epoch || contracts["update_protocol"]!=expected_update_protocol) exit 1
      if (!release_version(core["version"]) || core["tag"]!="core-v" core["version"] ||
          !hex(core["source_commit"],40) || !hex(core["manifest_sha256"],64) ||
          !release_version(web["version"]) || web["tag"]!="app-v" web["version"] ||
          !hex(web["source_commit"],40) || !hex(web["manifest_sha256"],64)) exit 1
      foundA=foundC=0
      for (i in an) {
        name=an[i]
        if (names[name]++ || !hex(ah[i],64) || as[i] !~ /^(0|[1-9][0-9]*)$/) exit 1
        if (name==archive) {foundA++; ahash=ah[i]; size=as[i]}
        if (name==archive ".sha256") {foundC++; chash=ah[i]; csize=as[i]}
      }
      if (foundA!=1 || foundC!=1 || ahash !~ /^[a-f0-9]{64}$/ || chash !~ /^[a-f0-9]{64}$/ ||
          size !~ /^(0|[1-9][0-9]*)$/ || csize !~ /^(0|[1-9][0-9]*)$/) exit 1
      print source "\t" ahash "\t" chash "\t" size "\t" csize "\t" core["version"] "\t" core["source_commit"] "\t" web["version"] "\t" web["source_commit"]
    }
  ' "$file.fields" || fail 'release completion manifest identity or target binding is invalid'
}

fetch() {
  local url="$1" destination="$2" limit="$3"
  curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --tlsv1.2 --connect-timeout 15 --max-time 180 --max-filesize "$limit" \
    --header 'Accept: application/vnd.github+json' --user-agent 'vibeface-installer' \
    --output "$destination" "$url" || fail "download failed (HTTP/network or GitHub API limit): $url"
  [[ $(wc -c < "$destination") -le $limit ]] || fail "download exceeds size limit: $url"
}

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  else
    shasum -a 256 "$1" | awk '{print $1}'
  fi
}

check_archive() {
  local archive="$1" package="$2" scratch="$3" length
  # Bound decompression before tar reads any member, then reject links and special files.
  length=$(gzip -dc "$archive" | head -c 536870913 | wc -c) || fail 'invalid or oversized compressed archive'
  ((length <= 536870912)) || fail 'expanded archive exceeds size limit'
  tar -tzf "$archive" > "$scratch/entries" || fail 'invalid tar archive'
  awk -v root="$package" '
    {
      path=$0; sub(/\/$/,"",path)
      if (path !~ /^[a-zA-Z0-9._\/-]+$/ || (path!=root && index(path,root "/")!=1)) exit 1
      n=split(path,parts,"/")
      for (i=1;i<=n;i++) if (parts[i]=="" || parts[i]=="." || parts[i]=="..") exit 1
      if (seen[path]++ || NR>4096) exit 1
    }
    END { if (NR==0) exit 1 }
  ' "$scratch/entries" || fail 'archive contains unsafe or duplicate paths'
  tar -tvzf "$archive" > "$scratch/types" || fail 'cannot inspect archive members'
  awk 'substr($0,1,1)!="-" && substr($0,1,1)!="d" {exit 1}' "$scratch/types" || fail 'archive contains links or special files'
}

parse_file_checksums() {
  local line name previous='' entry_pattern='^([a-f0-9]{64})  ([a-zA-Z0-9._/-]+)$'
  [[ -f "$1" ]] || fail 'package is missing FILES.sha256'
  while IFS= read -r line; do
    [[ $line =~ $entry_pattern ]] || fail 'invalid file checksum entry'
    name=${BASH_REMATCH[2]}
    [[ $name != FILES.sha256 ]] || fail 'invalid file checksum entry'
    case "/$name/" in *'/../'*|*'/./'*|*'//'*) fail 'unsafe file checksum path' ;; esac
    [[ $name != "$previous" ]] || fail 'duplicate file checksums'
    [[ $name > "$previous" ]] || fail 'file checksum entries are not in canonical order'
    printf '%s\t%s\n' "${BASH_REMATCH[1]}" "$name"
    previous=$name
  done < "$1"
  [[ -z $line && -n $previous ]] || fail 'invalid file checksum entry'
}

verify_build_info() {
  local file="$1" version="$2" target="$3" commit="$4" scratch="$5" pins="$6"
  json_fields "$file" build > "$scratch/build-fields" || fail 'invalid BUILD-INFO.json'
  awk -F '\t' -v version="$version" -v target="$target" -v commit="$commit" -v pins="$pins" -v expected_data_epoch="$AUTO16_DATA_EPOCH" -v expected_update_protocol="$AUTO16_UPDATE_PROTOCOL" -v expected_fields="$AUTO16_BUILD_FIELD_COUNT" '
    BEGIN { split(pins, dependency, "\t") }
    { info[$2]=$3 }
    END { exit !(NR==expected_fields && info["version"]==version && info["target"]==target && info["source_commit"]==commit && info["update_protocol"]==expected_update_protocol && info["data_epoch"]==expected_data_epoch && info["core_version"]==dependency[6] && info["core_source_commit"]==dependency[7] && info["app_version"]==dependency[8] && info["app_source_commit"]==dependency[9]) }
  ' "$scratch/build-fields" || fail 'BUILD-INFO does not match the release, platform, source commit, or data epoch'
}

verify_file_checksums() {
  local package="$1" scratch="$2" special present
  special=$(find "$package" ! -type f ! -type d -print) || fail 'cannot inspect package files'
  [[ -z $special ]] || fail 'package contains links or special files'
  parse_file_checksums "$package/FILES.sha256" > "$scratch/file-checksums"
  local hash name count=0
  while IFS=$'\t' read -r hash name; do
    [[ -f "$package/$name" && $(sha256 "$package/$name") == "$hash" ]] || fail 'package file checksum mismatch'
    count=$((count + 1))
  done < "$scratch/file-checksums"
  present=$(cd "$package" && find . -type f ! -path './FILES.sha256' | wc -l) || fail 'cannot inspect package files'
  [[ $count -eq $present ]] || fail 'file checksum coverage mismatch'
}

verify_package() {
  local package="$1" version="$2" target="$3" commit="$4" scratch="$5" pins="$6" entry
  for entry in "${AUTO16_NODE_REQUIRED_PATHS[@]}"; do
    [[ -f "$package/$entry" && -s "$package/$entry" ]] || fail "package is missing $entry"
  done
  verify_file_checksums "$package" "$scratch"
  verify_build_info "$package/BUILD-INFO.json" "$version" "$target" "$commit" "$scratch" "$pins"
  [[ -x "$package/$AUTO16_PROGRAM_CLI" && -x "$package/$AUTO16_PROGRAM_CORE" ]] || fail 'packaged CLI and Core binaries must be executable'
  [[ $("$package/$AUTO16_PROGRAM_CLI" --version) == "$AUTO16_PROGRAM_CLI $version" ]] || fail 'packaged CLI version does not match the release'
  local core_version
  core_version=$(awk -F '\t' '$2=="core_version" {print $3}' "$scratch/build-fields")
  [[ $("$package/$AUTO16_PROGRAM_CORE" --version) == "$AUTO16_PROGRAM_CORE $core_version" ]] || fail 'packaged Core version does not match the release'
}

normalize_abs_dir() {
  local p="$1"
  while [[ $p != / && $p == */ ]]; do
    p=${p%/}
  done
  printf '%s' "$p"
}

check_target_dirs() {
  [[ ! -L "$1" && ! -L "$1/releases" && ! -L "$2" ]] || fail 'installation directories must not be symbolic links'
}

install_release() (
  local channel=stable install_root='' bin_dir='' json_mode=false
  local target tag version package archive scratch='' lock='' destination='' complete=false
  local made_current=false made_bin=false rc=0
  local arg skip_next=false
  for arg in "$@"; do
    if "$skip_next"; then
      skip_next=false
      continue
    fi
    case "$arg" in
      --channel|--install-root|--bin-dir) skip_next=true ;;
      --json) json_mode=true ;;
    esac
  done
  if "$json_mode"; then
    JSON_MODE=true
    exec 3>&2
    exec 2>/dev/null
    JSON_ERR_FD=3
  fi
  while (($#)); do
    case "$1" in
      --channel|--install-root|--bin-dir)
        (($# >= 2)) || fail "missing value for $1"
        case "$1" in
          --channel) channel="$2" ;;
          --install-root) install_root="$2" ;;
          --bin-dir) bin_dir="$2" ;;
        esac
        shift 2 ;;
      --json)
        shift ;;
      --help|-h) usage; exit 0 ;;
      *) fail "unknown argument: ${1%%=*}" ;;
    esac
  done
  [[ $channel == stable || $channel == hourly ]] || fail 'channel must be stable or hourly'
  [[ -n "$install_root" && -n "$bin_dir" ]] || fail 'Specify --install-root and --bin-dir explicitly.'
  [[ $install_root == /* && $bin_dir == /* && $install_root != *$'\n'* && $bin_dir != *$'\n'* && $install_root != *$'\r'* && $bin_dir != *$'\r'* ]] || fail 'installation directories must be absolute paths without line breaks'
  install_root=$(normalize_abs_dir "$install_root")
  bin_dir=$(normalize_abs_dir "$bin_dir")
  case "$install_root/|$bin_dir/" in *'/./'*|*'/../'*) fail 'installation directories must be absolute paths without dot segments' ;; esac
  [[ $install_root != / && $bin_dir != / ]] || fail 'installation directories must not be the filesystem root'
  check_target_dirs "$install_root" "$bin_dir"
  [[ ! -e "$install_root/current" && ! -L "$install_root/current" ]] || fail 'current already exists; use vibeface update apply'
  [[ ! -e "$bin_dir/$AUTO16_PROGRAM_CLI" && ! -L "$bin_dir/$AUTO16_PROGRAM_CLI" ]] || fail 'vibeface already exists in the bin directory; use update apply for a managed installation'
  case "$(uname -s)/$(uname -m)" in
    Darwin/arm64|Darwin/aarch64) target="$AUTO16_TARGET_DARWIN_ARM64" ;;
    Linux/x86_64|Linux/amd64) target="$AUTO16_TARGET_LINUX_X64" ;;
    Linux/aarch64|Linux/arm64) target="$AUTO16_TARGET_LINUX_ARM64" ;;
    *) fail 'supported platforms: macOS Apple Silicon, Linux x64 and Linux ARM64 (glibc); Windows x64 installs with the PowerShell installer' ;;
  esac
  local tool
  for tool in curl awk sort tail head tar gzip mktemp wc uname; do
    command -v "$tool" >/dev/null 2>&1 || fail "required installation tool not found: $tool"
  done
  command -v sha256sum >/dev/null 2>&1 || command -v shasum >/dev/null 2>&1 || fail 'sha256sum or shasum is required'
  scratch=$(mktemp -d "${TMPDIR:-/tmp}/vibeface-install.XXXXXX") || fail 'cannot create temporary directory'
  trap '
    rc=$?
    if ! "$complete"; then
      if "$made_bin" && [[ -L "$bin_dir/$AUTO16_PROGRAM_CLI" && $(readlink "$bin_dir/$AUTO16_PROGRAM_CLI") == "$install_root/current/$AUTO16_PROGRAM_CLI" ]]; then rm "$bin_dir/$AUTO16_PROGRAM_CLI"; fi
      if "$made_current" && [[ -L "$install_root/current" && $(readlink "$install_root/current") == "releases/$version" ]]; then rm "$install_root/current"; fi
      if [[ -n $destination ]]; then rm -rf "$destination"; fi
      if [[ ${JSON_MODE:-false} == true && ${JSON_ERROR_EMITTED:-false} != true && $rc -ne 0 ]]; then
        emit_json_error "installation aborted unexpectedly (exit $rc)"
      fi
    fi
    [[ -z $lock ]] || rmdir "$lock" || true
    rm -rf "$scratch"
  ' EXIT
  trap 'exit 130' INT TERM
  fetch "https://api.github.com/repos/leaperone/vibeface/git/matching-refs/tags/cli-v" "$scratch/refs.json" 4194304
  json_fields "$scratch/refs.json" refs > "$scratch/refs" || fail 'invalid GitHub tag response'
  local candidate manifest_fields selected=false probed=0 prerelease=false
  [[ $channel == stable ]] || prerelease=true
  while IFS= read -r candidate; do
    [[ -n $candidate ]] || continue
    ((probed < 16)) || fail 'none of the 16 newest candidate releases is complete; cannot select the latest version safely'
    probed=$((probed + 1))
    fetch_optional "https://api.github.com/repos/leaperone/vibeface/releases/tags/$candidate" "$scratch/release-object.json" 4194304 'release lookup' || continue
    json_fields "$scratch/release-object.json" release > "$scratch/release-fields" || fail 'invalid GitHub release response'
    awk -F '\t' -v tag="$candidate" '$2=="tag_name" {name=$3} END {exit name!=tag}' "$scratch/release-fields" ||
      fail 'release lookup returned a different tag'
    awk -F '\t' -v pre="$prerelease" '$2=="draft" {draft=$3} $2=="prerelease" {p=$3} END {exit !(draft=="false" && p==pre)}' \
      "$scratch/release-fields" || continue
    version=${candidate#cli-v}
    package="vibeface-$version-$target"
    archive="$package.tar.gz"
    if ! fetch_optional "https://github.com/leaperone/vibeface/releases/download/$candidate/release.json" "$scratch/release.json" 1048576 'completion manifest'; then
      continue
    fi
    verify_completion "$scratch/release.json" "$candidate" "$version" "$target" "$archive" > "$scratch/manifest-fields"
    manifest_fields=$(cat "$scratch/manifest-fields")
    tag=$candidate
    selected=true
    break
  done < <(select_releases "$scratch/refs" "$channel")
  "$selected" || tag=''
  if [[ -z $tag ]]; then
    if [[ $channel == stable ]]; then fail 'no published Stable release; use --channel hourly explicitly to install a preview'; fi
    fail 'no published hourly release'
  fi
  version=${tag#cli-v}
  package="vibeface-$version-$target"
  archive="$package.tar.gz"
  fetch "https://api.github.com/repos/leaperone/vibeface/commits/$tag" "$scratch/commit.json" 4194304
  json_fields "$scratch/commit.json" object > "$scratch/commit-fields" || fail 'invalid release commit response'
  local commit
  commit=$(awk -F '\t' '$2=="sha" {print $3}' "$scratch/commit-fields")
  [[ $commit =~ ^[0-9a-f]{40}$ ]] || fail 'release tag has no valid source commit'
  [[ $(awk -F '\t' '{print $1}' <<< "$manifest_fields") == "$commit" ]] || fail 'completion manifest source does not match release tag'
  if ! "$json_mode"; then
    printf 'Downloading %s (%s)...\n' "$tag" "$target"
  fi
  fetch "https://github.com/leaperone/vibeface/releases/download/$tag/$archive" "$scratch/$archive" 134217728
  fetch "https://github.com/leaperone/vibeface/releases/download/$tag/$archive.sha256" "$scratch/checksum" 4096
  [[ $(wc -c < "$scratch/$archive" | tr -d ' ') == $(awk -F '\t' '{print $4}' <<< "$manifest_fields") &&
     $(wc -c < "$scratch/checksum" | tr -d ' ') == $(awk -F '\t' '{print $5}' <<< "$manifest_fields") ]] || fail 'release completion manifest target sizes mismatch'
  local expected actual
  expected=$(awk -v name="$archive" '
    NR==1 && NF==2 { file=$2; sub(/^\*/,"",file); if (file!=name || length($1)!=64 || $1 ~ /[^0-9a-fA-F]/) exit 1; hash=tolower($1); next }
    { exit 1 }
    END { if (NR!=1 || hash=="") exit 1; print hash }
  ' "$scratch/checksum") || fail 'checksum must name exactly the downloaded archive'
  [[ $(sha256 "$scratch/checksum") == $(awk -F '\t' '{print $3}' <<< "$manifest_fields") &&
     $expected == $(awk -F '\t' '{print $2}' <<< "$manifest_fields") ]] || fail 'completion manifest digest does not match target payload'
  actual=$(sha256 "$scratch/$archive")
  [[ $actual == "$expected" ]] || fail 'SHA256 mismatch; nothing was installed'
  check_archive "$scratch/$archive" "$package" "$scratch"
  mkdir "$scratch/unpack" || fail 'cannot create unpack directory'
  COPYFILE_DISABLE=1 tar -xzf "$scratch/$archive" --no-same-owner --no-same-permissions -C "$scratch/unpack" || fail 'cannot unpack release'
  verify_package "$scratch/unpack/$package" "$version" "$target" "$commit" "$scratch" "$manifest_fields"
  check_target_dirs "$install_root" "$bin_dir"
  mkdir -p "$install_root/releases" "$bin_dir" || fail 'cannot create installation directories'
  install_root=$(cd -- "$install_root" && pwd -P) || fail 'cannot resolve install_root'
  bin_dir=$(cd -- "$bin_dir" && pwd -P) || fail 'cannot resolve bin_dir'
  mkdir "$install_root/.install-lock" || fail 'another installer is active; no changes made'
  lock="$install_root/.install-lock"
  [[ ! -e "$install_root/current" && ! -L "$install_root/current" && ! -e "$bin_dir/$AUTO16_PROGRAM_CLI" && ! -L "$bin_dir/$AUTO16_PROGRAM_CLI" ]] || fail 'installation appeared during download; use update apply'
  [[ ! -e "$install_root/releases/$version" && ! -L "$install_root/releases/$version" ]] || fail 'release directory already exists; it was preserved'
  destination="$install_root/releases/$version"
  mv "$scratch/unpack/$package" "$destination" || fail 'cannot stage the verified release'
  ln -s "releases/$version" "$install_root/current" || fail 'cannot create the current release link'
  made_current=true
  ln -s "$install_root/current/$AUTO16_PROGRAM_CLI" "$bin_dir/$AUTO16_PROGRAM_CLI" || fail 'cannot create the CLI link'
  made_bin=true
  complete=true
  if "$json_mode"; then
    emit_json_success "$channel" "$tag" "$version" "$target" "$install_root" "$bin_dir" "$bin_dir/$AUTO16_PROGRAM_CLI"
  else
    printf 'Installed %s at %s\n' "$tag" "$bin_dir/$AUTO16_PROGRAM_CLI"
    printf 'No node data or services were created. Start your local node:\n  %q\n' "$bin_dir/$AUTO16_PROGRAM_CLI"
    printf 'After initialization, stop the foreground Node and install the user service with automatic updates on the %s channel:\n  %q service install\n' "$channel" "$bin_dir/$AUTO16_PROGRAM_CLI"
    # shellcheck disable=SC2016 # Print the PATH expression for the user to evaluate.
    case ":$PATH:" in *":$bin_dir:"*) ;; *) printf 'Add your bin directory to PATH, or use the absolute CLI path above:\n  export PATH=%q:"$PATH"\n' "$bin_dir" ;; esac
  fi
)

# The sourced production action reads fixture variables and calls the manager stubs.
# shellcheck disable=SC2034,SC2317,SC2329
service_self_test() (
  local service_script=$1 directory=$2 service data_dir domain=gui/fixture label=com.leaperone.vibeface.fixture action
  mkdir -p "$directory/data"
  service="$directory/service.plist"
  data_dir="$directory/data"
  printf 'identity and signed history fixture\n' > "$data_dir/history"
  printf 'attachment\000\377\n' > "$data_dir/attachment"
  cp "$data_dir/history" "$directory/history.expected"
  cp "$data_dir/attachment" "$directory/attachment.expected"
  sed -n '/^launchd_node_action() {$/,/^}$/p' "$service_script" > "$directory/action.sh"
  [[ -s "$directory/action.sh" ]] || fail 'self-test: missing launchd service action'
  # shellcheck source=/dev/null
  source "$directory/action.sh"

  model_count() { awk -v command="$1" '$1 == command {n++} END {print n+0}' "$directory/calls"; }
  reset_manager() {
    : > "$service"
    : > "$directory/calls"
    rm -f "$directory/cleaned" "$directory/stuck" "$directory/query-error" "$directory/bootout-error" "$directory/bootstrap-error" "$directory/query-overrun"
    printf '%s\n' "$1" > "$directory/state"
    printf '101\n' > "$directory/next-pid"
    printf '2\n' > "$directory/ticks"
    if [[ $1 == running ]]; then
      printf '100\n' > "$directory/pid"
      printf '1\n' > "$directory/children"
    else
      printf '0\n' > "$directory/pid"
      printf '0\n' > "$directory/children"
    fi
  }
  launchctl() {
    printf '%s\n' "$*" >> "$directory/calls"
    case "$1" in
      print)
        [[ $# == 2 && $2 == "$domain/$label" ]] || return 97
        if (( $(model_count print) > 350 )); then touch "$directory/query-overrun"; return 98; fi
        if [[ $(cat "$directory/state") == absent ]]; then
          printf 'Could not find service fixture.\n' >&2
          return 113
        fi
        if [[ $(cat "$directory/state") == removing && -f "$directory/query-error" ]]; then
          printf 'Operation not permitted.\n' >&2
          return 1
        fi
        ;;
      bootout)
        [[ $# == 2 && $2 == "$domain/$label" ]] || return 97
        [[ ! -f "$directory/bootout-error" ]] || return 1
        printf 'removing\n' > "$directory/state"
        ;;
      bootstrap)
        [[ $# == 3 && $2 == "$domain" && $3 == "$service" ]] || return 97
        [[ ! -f "$directory/bootstrap-error" ]] || return 1
        [[ $(cat "$directory/state") == absent && $(cat "$directory/children") == 0 ]] || return 97
        cp "$directory/next-pid" "$directory/pid"
        printf 'running\n' > "$directory/state"
        printf '1\n' > "$directory/children"
        ;;
      kickstart)
        [[ $# == 2 && $2 == "$domain/$label" ]] || return 97
        [[ $(cat "$directory/state") != absent ]] || return 1
        ;;
      *) return 97 ;;
    esac
  }
  sleep() {
    [[ $# == 1 && $1 == 0.1 ]] || return 97
    [[ ! -f "$directory/stuck" ]] || return 0
    local ticks
    ticks=$(cat "$directory/ticks")
    ticks=$((ticks - 1))
    printf '%s\n' "$ticks" > "$directory/ticks"
    if ((ticks == 0)); then
      printf 'absent\n' > "$directory/state"
      printf '0\n' > "$directory/pid"
      printf '0\n' > "$directory/children"
      touch "$directory/cleaned"
      printf 'children-stopped\n' >> "$directory/calls"
    fi
  }

  reset_manager running
  action=restart
  launchd_node_action
  [[ $(cat "$directory/state") == running && $(cat "$directory/pid") == 101 && -f "$directory/cleaned" ]] || fail 'self-test: restart did not replace the stopped process'
  [[ $(model_count bootout) == 1 && $(model_count bootstrap) == 1 && $(model_count kickstart) == 1 ]] || fail 'self-test: restart manager sequence'
  awk '/^children-stopped$/ {cleaned=1} /^bootstrap / && !cleaned {bad=1} END {exit bad}' "$directory/calls" || fail 'self-test: restarted before child cleanup'
  reset_manager idle
  launchd_node_action
  [[ $(cat "$directory/state") == running && $(cat "$directory/pid") == 101 ]] || fail 'self-test: restart of an idle registered service'
  reset_manager absent
  launchd_node_action
  [[ $(cat "$directory/state") == running && $(model_count bootout) == 0 ]] || fail 'self-test: restart of an unloaded service'
  reset_manager running
  action=start
  launchd_node_action
  [[ $(cat "$directory/pid") == 100 && $(model_count bootout) == 0 && $(model_count bootstrap) == 0 ]] || fail 'self-test: start disturbed a running service'
  reset_manager absent
  launchd_node_action
  [[ $(cat "$directory/state") == running && $(model_count bootstrap) == 1 ]] || fail 'self-test: start did not bootstrap an unloaded service'
  reset_manager running
  action=stop
  launchd_node_action
  [[ $(cat "$directory/state") == removing && $(model_count bootstrap) == 0 && $(model_count kickstart) == 0 ]] || fail 'self-test: stop restarted the service'
  reset_manager running
  action=restart
  touch "$directory/stuck"
  if launchd_node_action > "$directory/output" 2>&1; then fail 'self-test: restart ignored incomplete removal'; fi
  [[ $(model_count bootstrap) == 0 && $(model_count kickstart) == 0 && ! -f "$directory/query-overrun" ]] || fail 'self-test: restart did not bound removal observation'
  reset_manager running
  touch "$directory/query-error"
  if launchd_node_action > "$directory/output" 2>&1; then fail 'self-test: query failure counted as removal'; fi
  [[ $(model_count bootstrap) == 0 && $(model_count kickstart) == 0 ]] || fail 'self-test: query failure restarted the service'
  reset_manager running
  touch "$directory/bootout-error"
  if launchd_node_action > "$directory/output" 2>&1; then fail 'self-test: bootout failure ignored'; fi
  [[ $(model_count bootstrap) == 0 && $(model_count kickstart) == 0 ]] || fail 'self-test: failed stop restarted the service'
  reset_manager absent
  touch "$directory/bootstrap-error"
  if launchd_node_action > "$directory/output" 2>&1; then fail 'self-test: bootstrap failure ignored'; fi
  [[ $(model_count kickstart) == 0 ]] || fail 'self-test: kickstart followed a failed bootstrap'
  reset_manager running
  rm "$service"
  if launchd_node_action > "$directory/output" 2>&1; then fail 'self-test: missing service was accepted'; fi
  [[ ! -s "$directory/calls" ]] || fail 'self-test: missing service reached the manager'
  cmp "$data_dir/history" "$directory/history.expected" || fail 'self-test: service action changed history'
  cmp "$data_dir/attachment" "$directory/attachment.expected" || fail 'self-test: service action changed attachment bytes'
  printf 'User service self-test passed: asynchronous restart, cleanup ordering, stop/start, failure protection and preserved data.\n'
)

self_test() (
  local test_dir script fixture version target package case_dir core_version app_version core_commit app_commit
  script=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")
  test_dir=$(mktemp -d "${TMPDIR:-/tmp}/vibeface-installer-test.XXXXXX")
  trap 'rm -rf "$test_dir"' EXIT
  test_dir=$(cd "$test_dir" && pwd -P)
  fixture="$test_dir/fixture"
  mkdir -p "$fixture/bin"
  export VIBEFACE_INSTALL_FIXTURE="$fixture"
  export VIBEFACE_INSTALL_REAL_LN
  VIBEFACE_INSTALL_REAL_LN=$(command -v ln)
  cat > "$fixture/bin/curl" <<'MOCK'
#!/usr/bin/env bash
set -euo pipefail
output=''
[[ ! -f "$VIBEFACE_INSTALL_FIXTURE/http-failure" ]] || exit 22
while (($#)); do
  case "$1" in
    --output|-o) output=$2; shift 2 ;;
    -w) writeout=$2; shift 2 ;;
    --proto|--proto-redir|--connect-timeout|--max-time|--max-filesize|--header|--user-agent) shift 2 ;;
    --*) shift ;;
    *) url=$1; shift ;;
  esac
 done
case "$url" in
  *'/git/matching-refs/tags/cli-v') cp "$VIBEFACE_INSTALL_FIXTURE/refs.json" "$output" ;;
  */releases/tags/*)
    printf '%s\n' "$url" >> "$VIBEFACE_INSTALL_FIXTURE/lookups"
    tag=${url##*/releases/tags/}
    rcode=404
    if [[ -f "$VIBEFACE_INSTALL_FIXTURE/release/$tag.json" ]]; then
      rcode=200
      cp "$VIBEFACE_INSTALL_FIXTURE/release/$tag.json" "$output"
    else
      : > "$output"
    fi
    [[ ${writeout:-} != '%{http_code}' ]] || printf '%s' "$rcode"
    exit 0 ;;
  *'/commits/'*) printf '{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","nested":{"sha":"ignored"}}' > "$output" ;;
  */releases/download/*/release.json)
    tag=${url#*://github.com/leaperone/vibeface/releases/download/}
    tag=${tag%/release.json}
    mcode=200
    if [[ -f "$VIBEFACE_INSTALL_FIXTURE/marker-code/$tag" ]]; then mcode=$(tr -d '[:space:]' < "$VIBEFACE_INSTALL_FIXTURE/marker-code/$tag"); fi
    if [[ $mcode == 404 ]]; then
      : > "$output"
    elif [[ -f "$VIBEFACE_INSTALL_FIXTURE/marker-body/$tag.json" ]]; then
      cp "$VIBEFACE_INSTALL_FIXTURE/marker-body/$tag.json" "$output"
    else
      cp "$VIBEFACE_INSTALL_FIXTURE/release.json" "$output"
    fi
    [[ ${writeout:-} != '%{http_code}' ]] || printf '%s' "$mcode"
    exit 0 ;;
  *.tar.gz.sha256) cp "$VIBEFACE_INSTALL_FIXTURE/checksum" "$output" ;;
  *.tar.gz) cp "$VIBEFACE_INSTALL_FIXTURE/package.tar.gz" "$output" ;;
  *) exit 22 ;;
esac
[[ ${writeout:-} != '%{http_code}' ]] || printf '200'
MOCK
  cat > "$fixture/bin/uname" <<'MOCK'
#!/usr/bin/env bash
if [[ $1 == -s ]]; then cat "$VIBEFACE_INSTALL_FIXTURE/os"; else cat "$VIBEFACE_INSTALL_FIXTURE/arch"; fi
MOCK
  cat > "$fixture/bin/ln" <<'MOCK'
#!/usr/bin/env bash
if [[ -f "$VIBEFACE_INSTALL_FIXTURE/fail-link" && ${2:-} == */current/vibeface ]]; then exit 1; fi
exec "$VIBEFACE_INSTALL_REAL_LN" "$@"
MOCK
  chmod +x "$fixture/bin/curl" "$fixture/bin/uname" "$fixture/bin/ln"
  printf 'Linux\n' > "$fixture/os"
  printf 'x86_64\n' > "$fixture/arch"
  export PATH="$fixture/bin:$PATH"
  # TAG:DRAFT:PRERELEASE creates a release; a bare TAG has no release yet.
  write_releases() {
    local spec tag draft prerelease separator=''
    rm -rf "$fixture/release"
    mkdir -p "$fixture/release"
    printf '[' > "$fixture/refs.json"
    for spec in "$@"; do
      IFS=: read -r tag draft prerelease <<< "$spec"
      printf '%s{"ref":"refs/tags/%s","object":{"sha":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","type":"commit"}}' "$separator" "$tag" >> "$fixture/refs.json"
      separator=,
      [[ -z $draft ]] || printf '{"tag_name":"%s","draft":%s,"prerelease":%s,"assets":[]}\n' \
        "$tag" "$draft" "$prerelease" > "$fixture/release/$tag.json"
    done
    printf ']\n' >> "$fixture/refs.json"
  }
  cat > "$fixture/refs.json" <<'JSON'
[
 {"ref":"refs/tags/cli-v0.0.1-hourly.20261017020000","url":"quoted \"ref\": \"refs/tags/cli-v999.9.9\""},
 {"ref":"refs/tags/core-v999.0.0"},
 {"ref":"refs/tags/www-v999.0.0-hourly.20261017220000"},
 {"ref":"refs/tags/mobile-v999.0.0-hourly.20261017220000"},
 {"ref":"refs/tags/v999.0.0"},
 {"ref":"refs/tags/cli-v1.9.0"},
 {"ref":"refs/tags/cli-v0.0.1-hourly.20261017100000","object":{"type":"tag"}},
 {"ref":"refs/tags/cli-v1.10.0"},
 {"ref":"refs/tags/cli-v999.0.0-rc.1"},
 {"ref":"refs/tags/cli-v0.0.1-hourly.20260229010000"},
 {"ref":"refs/tags/cli-v01.2.3"},
 {"ref":"refs/tags/cli-v18446744073709551616.0.0"},
 {"ref":"refs/tags/cli-v0.0.1-hourly.20261017240000"},
 {"ref":"refs/tags/cli-v0.0.1-hourly.20261017"},
 {"ref":"refs/tags/cli-v0.0.1-nightly.20261018.1"}
]
JSON
  json_fields "$fixture/refs.json" refs > "$fixture/fields" || fail 'self-test: tag refs did not parse'
  [[ $(select_release "$fixture/fields" stable) == cli-v1.10.0 ]] || fail 'self-test: Stable numeric sorting or channel isolation'
  [[ $(select_release "$fixture/fields" hourly) == cli-v0.0.1-hourly.20261017100000 ]] || fail 'self-test: hourly numeric sorting or channel isolation'
  local bad_ref
  for bad_ref in refs/heads/cli-v1.0.0 refs/abcde/cli-v1.0.0 'refs/tags/cli-v1.0.0;id' refs/tags/../cli-v1.0.0 refs/tags/cli-v1.0.0/x; do
    printf '[{"ref":"%s"}]\n' "$bad_ref" > "$fixture/bad-refs.json"
    json_fields "$fixture/bad-refs.json" refs > "$fixture/bad-fields"
    [[ ! -s "$fixture/bad-fields" ]] || fail "self-test: accepted tag ref $bad_ref"
  done
  printf '[{"ref":"refs/tags/cli-v0.0.1-hourly.20261017020000"}]\n' > "$fixture/compact.json"
  json_fields "$fixture/compact.json" refs > "$fixture/compact-fields"
  awk 'BEGIN { print "["; print "{"; print "\"ref\":"; print "\"refs/tags/cli-v0.0.1-hourly.20261017020000\","; printf "\"url\":\""; for (i=0;i<10000;i++) printf "ignored "; print "\""; print "}"; print "]" }' > "$fixture/pretty.json"
  json_fields "$fixture/pretty.json" refs > "$fixture/pretty-fields"
  cmp "$fixture/compact-fields" "$fixture/pretty-fields" || fail 'self-test: pretty JSON changed tag fields'
  write_releases cli-v0.0.1-hourly.20261017020000:false:true cli-v0.0.1-hourly.20261017100000:false:true cli-v1.9.0:false:false
  version=0.0.1-hourly.20261017100000
  core_version=2.3.4; app_version=3.4.5-rc.2
  core_commit=bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
  app_commit=cccccccccccccccccccccccccccccccccccccccc
  target=x86_64-unknown-linux-gnu
  package="vibeface-$version-$target"
  mkdir -p "$fixture/source/$package"
  write_build_fixture() {
    printf '{"version":"%s","target":"%s","source_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","update_protocol":1,"data_epoch":1,"core_version":"%s","core_source_commit":"%s","app_version":"%s","app_source_commit":"%s"}\n' \
      "$version" "$target" "$core_version" "$core_commit" "$app_version" "$app_commit" > "$fixture/source/$package/BUILD-INFO.json"
  }
  local entry
  for entry in README.md RUNTIME-REQUIREMENTS.md scripts/install-node-service.sh docs/node.md docs/releasing.md \
    web/_shell.html web/index.html web/_redirects web/_headers web/.vibeface-build.json \
    web/vibeface_secure.js web/vibeface_secure_bg.wasm; do
    mkdir -p "$fixture/source/$package/$(dirname "$entry")"
    printf 'test fixture\n' > "$fixture/source/$package/$entry"
  done
  write_build_fixture
  printf '#!/bin/sh\nprintf "vibeface %s\\n"\n' "$version" > "$fixture/source/$package/vibeface"
  printf '#!/bin/sh\nprintf "vibeface-core %s\\n"\n' "$core_version" > "$fixture/source/$package/vibeface-core"
  chmod +x "$fixture/source/$package/vibeface" "$fixture/source/$package/vibeface-core"
  repack_fixture() {
    (cd "$fixture/source/$package" && find . -type f ! -name FILES.sha256 | LC_ALL=C sort | while IFS= read -r file; do printf '%s  %s\n' "$(sha256 "$file")" "${file#./}"; done) > "$fixture/source/$package/FILES.sha256"
    tar -czf "$fixture/package.tar.gz" -C "$fixture/source" "$package"
    printf '%s  %s.tar.gz\n' "$(sha256 "$fixture/package.tar.gz")" "$package" > "$fixture/checksum"
    write_marker
  }
  write_marker() {
    local checksum_hash archive_hash archive_size checksum_size
    checksum_hash=$(sha256 "$fixture/checksum")
    archive_hash=$(sha256 "$fixture/package.tar.gz")
    archive_size=$(wc -c < "$fixture/package.tar.gz" | tr -d ' ')
    checksum_size=$(wc -c < "$fixture/checksum" | tr -d ' ')
    printf '{"app":"cli","version":"%s","tag":"cli-v%s","source_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","channel":"hourly","schema":1,"contracts":{"data_epoch":1,"update_protocol":1},"dependencies":{"core":{"tag":"core-v%s","version":"%s","source_commit":"%s","manifest_sha256":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"},"app":{"tag":"app-v%s","version":"%s","source_commit":"%s","manifest_sha256":"eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee"}},"assets":[{"name":"%s.tar.gz","size":%s,"sha256":"%s"},{"name":"%s.tar.gz.sha256","size":%s,"sha256":"%s"}]}\n' \
      "$version" "$version" "$core_version" "$core_version" "$core_commit" "$app_version" "$app_version" "$app_commit" "$package" "$archive_size" "$archive_hash" "$package" "$checksum_size" "$checksum_hash" > "$fixture/release.json"
  }
  expect_failure() {
    if bash "$script" --channel "$1" --install-root "$case_dir/root" --bin-dir "$case_dir/bin" > "$case_dir/output" 2>&1; then
      fail "self-test: expected failure for $2"
    fi
    awk -v message="$2" 'index($0,message) {found=1} END {exit !found}' "$case_dir/output" || { cat "$case_dir/output" >&2; fail "self-test: missing error: $2"; }
  }
  repack_fixture
  case_dir="$test_dir/success"
  mkdir "$case_dir"
  bash "$script" --channel hourly --install-root "$case_dir/root" --bin-dir "$case_dir/bin" > "$case_dir/output"
  [[ $("$case_dir/bin/vibeface" --version) == "vibeface $version" ]] || fail 'self-test: installed CLI'
  [[ $(readlink "$case_dir/root/current") == "releases/$version" ]] || fail 'self-test: current layout'
  [[ $(readlink "$case_dir/bin/vibeface") == "$case_dir/root/current/vibeface" ]] || fail 'self-test: bin layout'
  [[ -f "$case_dir/root/releases/$version/scripts/install-node-service.sh" ]] || fail 'self-test: incomplete package'
  [[ $("$case_dir/root/current/vibeface-core" --version) == 'vibeface-core 2.3.4' ]] || fail 'self-test: independently versioned Core binary'
  awk -F '\t' '
    $2=="core_version" && $3=="2.3.4" {core=1}
    $2=="app_version" && $3=="3.4.5-rc.2" {web=1}
    END {exit !(core && web)}
  ' <(json_fields "$case_dir/root/current/BUILD-INFO.json" build) || fail 'self-test: independent component versions changed during installation'
  expect_failure hourly 'current already exists'
  [[ $(readlink "$case_dir/root/current") == "releases/$version" ]] || fail 'self-test: existing installation changed'
  local platform old_package
  for platform in aarch64-unknown-linux-gnu aarch64-apple-darwin x86_64-unknown-linux-gnu; do
    old_package="$package"
    target="$platform"
    package="vibeface-$version-$target"
    if [[ $old_package != "$package" ]]; then mv "$fixture/source/$old_package" "$fixture/source/$package"; fi
    write_build_fixture
    case "$target" in
      aarch64-apple-darwin) printf 'Darwin\n' > "$fixture/os"; printf 'arm64\n' > "$fixture/arch" ;;
      aarch64-unknown-linux-gnu) printf 'Linux\n' > "$fixture/os"; printf 'aarch64\n' > "$fixture/arch" ;;
      *) printf 'Linux\n' > "$fixture/os"; printf 'x86_64\n' > "$fixture/arch" ;;
    esac
    repack_fixture
    case_dir="$test_dir/$target"
    mkdir "$case_dir"
    bash "$script" --channel hourly --install-root "$case_dir/root" --bin-dir "$case_dir/bin" > "$case_dir/output"
    [[ -f "$case_dir/root/releases/$version/BUILD-INFO.json" ]] || fail "self-test: platform selection $target"
  done
  case_dir="$test_dir/link-failure"
  mkdir "$case_dir"
  : > "$fixture/fail-link"
  expect_failure hourly 'cannot create the CLI link'
  [[ ! -e "$case_dir/root/current" && ! -L "$case_dir/root/current" && ! -e "$case_dir/root/releases/$version" ]] || fail 'self-test: activation failure left a selected or partial release'
  rm "$fixture/fail-link"
  case_dir="$test_dir/checksum"
  mkdir "$case_dir"
  printf '%064d  %s.tar.gz\n' 0 "$package" > "$fixture/checksum"
  expect_failure hourly 'completion manifest digest'
  [[ ! -e "$case_dir/root/current" && ! -L "$case_dir/root/current" ]] || fail 'self-test: failed checksum activated a release'
  repack_fixture
  case_dir="$test_dir/checksum-name"
  mkdir "$case_dir"
  printf '%s  ../%s.tar.gz\n' "$(sha256 "$fixture/package.tar.gz")" "$package" > "$fixture/checksum"
  expect_failure hourly 'completion manifest target sizes mismatch'
  repack_fixture
  case_dir="$test_dir/symlink"
  mkdir "$case_dir"
  ln -s /tmp/vibeface-outside "$fixture/source/$package/link"
  repack_fixture
  expect_failure hourly 'archive contains links or special files'
  rm "$fixture/source/$package/link"
  case_dir="$test_dir/absolute-path"
  mkdir "$case_dir"
  tar -czPf "$fixture/package.tar.gz" "$fixture/source/$package" 2>/dev/null
  printf '%s  %s.tar.gz\n' "$(sha256 "$fixture/package.tar.gz")" "$package" > "$fixture/checksum"
  write_marker
  expect_failure hourly 'archive contains unsafe or duplicate paths'
  repack_fixture
  case_dir="$test_dir/package-protocol"
  mkdir "$case_dir"
  sed 's/"update_protocol":1/"update_protocol":2/' "$fixture/source/$package/BUILD-INFO.json" > "$fixture/unsupported-build"
  cp "$fixture/unsupported-build" "$fixture/source/$package/BUILD-INFO.json"
  repack_fixture
  expect_failure hourly 'BUILD-INFO does not match'
  sed 's/"update_protocol":2/"update_protocol":1/' "$fixture/source/$package/BUILD-INFO.json" > "$fixture/supported-build"
  cp "$fixture/supported-build" "$fixture/source/$package/BUILD-INFO.json"
  repack_fixture
  local unsupported_epoch
  for unsupported_epoch in 0 2 12; do
    case_dir="$test_dir/data-epoch-$unsupported_epoch"
    mkdir "$case_dir"
    sed "s/\"data_epoch\":1/\"data_epoch\":$unsupported_epoch/" "$fixture/supported-build" > "$fixture/unsupported-build"
    cp "$fixture/unsupported-build" "$fixture/source/$package/BUILD-INFO.json"
    repack_fixture
    expect_failure hourly 'BUILD-INFO does not match'
  done
  cp "$fixture/supported-build" "$fixture/source/$package/BUILD-INFO.json"
  repack_fixture
  local identity_field
  for identity_field in core_version app_version; do
    case_dir="$test_dir/unpinned-$identity_field"
    mkdir "$case_dir"
    sed "s/\"$identity_field\":\"[^\"]*\"/\"$identity_field\":\"0.0.1\"/" "$fixture/supported-build" > "$fixture/source/$package/BUILD-INFO.json"
    repack_fixture
    expect_failure hourly 'BUILD-INFO does not match'
  done
  for identity_field in core_source_commit app_source_commit; do
    case_dir="$test_dir/foreign-$identity_field"
    mkdir "$case_dir"
    sed "s/\"$identity_field\":\"[^\"]*\"/\"$identity_field\":\"ffffffffffffffffffffffffffffffffffffffff\"/" "$fixture/supported-build" > "$fixture/source/$package/BUILD-INFO.json"
    repack_fixture
    expect_failure hourly 'BUILD-INFO does not match'
  done
  cp "$fixture/supported-build" "$fixture/source/$package/BUILD-INFO.json"
  repack_fixture
  cp "$fixture/release.json" "$fixture/valid-marker"
  local invalid_marker label expected_error
  while IFS='|' read -r label invalid_marker expected_error; do
    case_dir="$test_dir/manifest-$label"
    mkdir "$case_dir"
    sed "$invalid_marker" "$fixture/valid-marker" > "$fixture/release.json"
    expect_failure hourly "$expected_error"
    [[ ! -e "$case_dir/root" ]] || fail 'self-test: an invalid dependency manifest created installation directories'
  done <<'CASES'
contract-type|s/"data_epoch":1/"data_epoch":"1"/|invalid release completion manifest JSON
contract-extra|s/"contracts":{/"contracts":{"unexpected":1,/|invalid release completion manifest JSON
contract-duplicate|s/"data_epoch":1/"data_epoch":1,"data_epoch":1/|invalid release completion manifest JSON
contract-unsupported|s/"data_epoch":1/"data_epoch":2/|release completion manifest identity or target binding is invalid
dependency-extra|s/"tag":"core-v/"unexpected":1,"tag":"core-v/|invalid release completion manifest JSON
dependency-kind|s/"tag":"core-v/"tag":"app-v/|release completion manifest identity or target binding is invalid
dependency-version|s/"tag":"core-v2.3.4"/"tag":"core-v9.0.0"/|release completion manifest identity or target binding is invalid
dependency-digest|s/dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd/bad/|release completion manifest identity or target binding is invalid
dependency-missing|s/,"manifest_sha256":"dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd"//|invalid release completion manifest JSON
double-comma|s/"data_epoch":1,/"data_epoch":1,,/|invalid release completion manifest JSON
CASES
  cp "$fixture/valid-marker" "$fixture/release.json"
  case_dir="$test_dir/unknown-build-field"
  mkdir "$case_dir"
  sed 's/}$/,"legacy":true}/' "$fixture/supported-build" > "$fixture/source/$package/BUILD-INFO.json"
  repack_fixture
  expect_failure hourly 'invalid BUILD-INFO.json'
  cp "$fixture/supported-build" "$fixture/source/$package/BUILD-INFO.json"
  case_dir="$test_dir/manifest"
  mkdir "$case_dir"
  printf '{"version":"wrong","target":"%s","source_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","update_protocol":1,"data_epoch":1,"core_version":"%s","core_source_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa","app_version":"%s","app_source_commit":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}\n' "$target" "$version" "$version" > "$fixture/source/$package/BUILD-INFO.json"
  repack_fixture
  expect_failure hourly 'BUILD-INFO does not match'
  case_dir="$test_dir/bin-conflict"
  mkdir -p "$case_dir/bin"
  printf 'preserve me\n' > "$case_dir/bin/vibeface"
  expect_failure hourly 'already exists in the bin directory'
  [[ $(cat "$case_dir/bin/vibeface") == 'preserve me' ]] || fail 'self-test: bin conflict changed'
  case_dir="$test_dir/no-stable"
  mkdir "$case_dir"
  write_releases "cli-v$version:false:true"
  expect_failure stable 'no published Stable release'
  [[ ! -e "$case_dir/root" ]] || fail 'self-test: no Stable release created installation directories'
  case_dir="$test_dir/http-failure"
  mkdir "$case_dir"
  : > "$fixture/http-failure"
  expect_failure stable 'download failed (HTTP/network or GitHub API limit)'
  rm "$fixture/http-failure"
  reset_progressive_markers() { rm -rf "$fixture/marker-code" "$fixture/marker-body"; }
  marker_code() {
    mkdir -p "$fixture/marker-code"
    printf '%s' "$2" > "$fixture/marker-code/$1"
  }
  progressive_releases() {
    write_releases cli-v0.0.1-hourly.20261017220000:false:true "cli-v$version:false:true" cli-v1.9.0:false:false
  }
  cp "$fixture/supported-build" "$fixture/source/$package/BUILD-INFO.json"
  repack_fixture
  production_manifest="$(dirname "$script")/scripts/fixtures/cli-release-completion.json"
  if [[ -f $production_manifest ]]; then
    json_fields "$production_manifest" completion > "$test_dir/production.fields" ||
      fail 'self-test: production release.json failed completion parse'
    awk -F '\t' '
      $2=="name" && $3 ~ /-unknown-linux-gnu\.tar\.gz$/ && $3 !~ /\.sha256$/ { found=1 }
      END { exit !found }
    ' "$test_dir/production.fields" || fail 'self-test: production manifest missing linux-gnu archive binding'
  else
    fail 'self-test: production release.json fixture is missing'
  fi
  progressive_releases
  reset_progressive_markers
  marker_code cli-v0.0.1-hourly.20261017220000 404
  case_dir="$test_dir/progressive-fallback"
  mkdir -p "$case_dir/root" "$case_dir/bin"
  bash "$script" --channel hourly --install-root "$case_dir/root" --bin-dir "$case_dir/bin" > "$case_dir/output"
  [[ $("$case_dir/bin/vibeface" --version) == "vibeface $version" ]] || fail 'self-test: progressive fallback installed older complete release'
  reset_progressive_markers
  marker_code cli-v0.0.1-hourly.20261017220000 200
  mkdir -p "$fixture/marker-body"
  printf '{not-json' > "$fixture/marker-body/cli-v0.0.1-hourly.20261017220000.json"
  case_dir="$test_dir/corrupt-marker"
  mkdir "$case_dir"
  expect_failure hourly 'invalid release completion manifest JSON'
  [[ ! -e "$case_dir/root/current" && ! -L "$case_dir/root/current" ]] || fail 'self-test: corrupt marker left a partial installation'
  reset_progressive_markers
  progressive_releases
  marker_code cli-v0.0.1-hourly.20261017220000 200
  write_marker
  mkdir -p "$fixture/marker-body"
  cp "$fixture/release.json" "$fixture/marker-body/cli-v0.0.1-hourly.20261017220000.json"
  sed 's/"tag":"cli-v'"$version"'"/"tag":"cli-v0.0.1-hourly.20261017220000"/' \
    "$fixture/marker-body/cli-v0.0.1-hourly.20261017220000.json" > "$fixture/marker-body/cli-v0.0.1-hourly.20261017220000.json.tmp"
  mv "$fixture/marker-body/cli-v0.0.1-hourly.20261017220000.json.tmp" "$fixture/marker-body/cli-v0.0.1-hourly.20261017220000.json"
  case_dir="$test_dir/marker-identity"
  mkdir "$case_dir"
  expect_failure hourly 'release completion manifest identity or target binding is invalid'
  reset_progressive_markers
  write_releases "cli-v$version:false:true"
  marker_code "cli-v$version" 503
  case_dir="$test_dir/marker-transport"
  mkdir "$case_dir"
  expect_failure hourly 'completion manifest request failed with HTTP 503'
  reset_progressive_markers
  repack_fixture
  marker_code "cli-v$version" 200
  mkdir -p "$fixture/marker-body"
  write_marker
  cp "$fixture/release.json" "$fixture/marker-body/cli-v$version.json"
  sed 's/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/' \
    "$fixture/marker-body/cli-v$version.json" > "$fixture/marker-body/cli-v$version.json.tmp"
  mv "$fixture/marker-body/cli-v$version.json.tmp" "$fixture/marker-body/cli-v$version.json"
  case_dir="$test_dir/manifest-source"
  mkdir "$case_dir"
  expect_failure hourly 'completion manifest source does not match release tag'
  reset_progressive_markers
  progressive_releases
  marker_code cli-v0.0.1-hourly.20261017220000 404
  marker_code cli-v0.0.1-hourly.20261017100000 404
  case_dir="$test_dir/no-complete-channel"
  mkdir "$case_dir"
  expect_failure hourly 'no published hourly release'
  reset_progressive_markers
  local skipped
  for skipped in cli-v0.0.1-hourly.20261017220000:true:true cli-v0.0.1-hourly.20261017220000:false:false cli-v0.0.1-hourly.20261017220000; do
    write_releases "$skipped" "cli-v$version:false:true"
    case_dir="$test_dir/skip-${skipped//:/-}"
    mkdir "$case_dir"
    bash "$script" --channel hourly --install-root "$case_dir/root" --bin-dir "$case_dir/bin" > "$case_dir/output"
    [[ $("$case_dir/bin/vibeface" --version) == "vibeface $version" ]] || fail "self-test: $skipped was not skipped"
  done
  write_releases cli-v0.0.1-hourly.20261017220000:false:true "cli-v$version:false:true"
  cp "$fixture/release/cli-v$version.json" "$fixture/release/cli-v0.0.1-hourly.20261017220000.json"
  case_dir="$test_dir/release-tag-mismatch"
  mkdir "$case_dir"
  expect_failure hourly 'release lookup returned a different tag'
  printf '{"name":"Readable title","tag_name":"cli-v%s","draft":false,"prerelease":true}\n' "$version" > "$fixture/human-title.json"
  json_fields "$fixture/human-title.json" release > "$fixture/human-title.fields"
  [[ $(awk -F '\t' '$2=="tag_name" {print $3}' "$fixture/human-title.fields") == "cli-v$version" ]] || fail 'self-test: release title changed tag parsing'
  local n missing=()
  for ((n=0; n<16; n++)); do missing+=("cli-v0.0.1-hourly.20261018$(printf '%02d0000' "$n")"); done
  write_releases "${missing[@]:1}" "cli-v$version:false:true"
  case_dir="$test_dir/probe-limit-reached"
  mkdir "$case_dir"
  : > "$fixture/lookups"
  bash "$script" --channel hourly --install-root "$case_dir/root" --bin-dir "$case_dir/bin" > "$case_dir/output"
  [[ $("$case_dir/bin/vibeface" --version) == "vibeface $version" && $(wc -l < "$fixture/lookups") -eq 16 ]] || fail 'self-test: sixteenth candidate was not looked up'
  write_releases "${missing[@]}" "cli-v$version:false:true"
  case_dir="$test_dir/probe-limit-exceeded"
  mkdir "$case_dir"
  : > "$fixture/lookups"
  expect_failure hourly 'none of the 16 newest candidate releases is complete'
  [[ $(wc -l < "$fixture/lookups") -eq 16 ]] || fail 'self-test: candidate lookup bound was exceeded'
  assert_installer_json() {
    local file="$1" mode="$2"
    [[ $(wc -l < "$file" | tr -d ' ') -eq 1 ]] || fail "self-test: JSON $mode output must be a single line"
    LC_ALL=C awk -v mode="$mode" -v expected_channel="${3:-}" -v expected_tag="${4:-}" \
      -v expected_version="${5:-}" -v expected_target="${6:-}" -v expected_root="${7:-}" \
      -v expected_bin="${8:-}" -v expected_cli="${9:-}" -v expected_code="${10:-}" \
      -v expected_msg="${11:-}" -v expected_action="${12:-}" '
      function error() { invalid=1; exit 1 }
      function unescape(s, out, i, len, ch, hex) {
        s=substr(s,2,length(s)-2); out=""; i=1; len=length(s)
        while (i<=len) {
          ch=substr(s,i,1)
          if (ch=="\\") {
            i++; if (i>len) error()
            ch=substr(s,i,1)
            if (ch=="\"" || ch=="\\" || ch=="/") out=out ch
            else if (ch=="b") out=out "\b"
            else if (ch=="f") out=out "\f"
            else if (ch=="n") out=out "\n"
            else if (ch=="r") out=out "\r"
            else if (ch=="t") out=out "\t"
            else if (ch=="u") {
              hex=substr(s,i+1,4); if (hex !~ /^[0-9a-fA-F]{4}$/) error()
              i+=4; out=out "?"
            } else error()
          } else {
            out=out ch
          }
          i++
        }
        return out
      }
      function consume(token, ctx, name, val) {
        if (closed) error()
        if (!depth) {
          if (started++ || token!="{") error()
          depth=1; kind[depth]="{"; scope[depth]="root"; state[depth]="first"
          return
        }
        ctx=scope[depth]
        if (token=="}" || token=="]") {
          if ((token=="}" ? kind[depth]!="{" : kind[depth]!="[") || (state[depth]!="after" && state[depth]!="first")) error()
          depth--; if (!depth) closed=1
          return
        }
        if (token==",") {
          if (state[depth]!="after") error()
          state[depth]=(kind[depth]=="{" ? "key" : "value"); return
        }
        if (token==":") {
          if (state[depth]!="colon") error()
          state[depth]="value"; return
        }
        if (kind[depth]=="{" && (state[depth]=="first" || state[depth]=="key")) {
          if (token !~ /^"[a-z_][a-z0-9_]*"$/) error()
          name=substr(token,2,length(token)-2)
          if (seen[ctx SUBSEP name]++) error()
          key[depth]=name; state[depth]="colon"; return
        }
        if (state[depth]!="value" && !(kind[depth]=="[" && state[depth]=="first")) error()
        name=key[depth]
        if (ctx=="root" && name=="next_command") {
          if (token!="[") error()
          state[depth]="after"; depth++; kind[depth]="["; scope[depth]="next_command"; state[depth]="first"; return
        }
        if (ctx=="root" && name=="error") {
          if (token!="{") error()
          state[depth]="after"; depth++; kind[depth]="{"; scope[depth]="error"; state[depth]="first"; return
        }
        if (ctx=="next_command") {
          if (token !~ /^"/) error()
          next_cmd[++next_len]=unescape(token)
          state[depth]="after"; return
        }
        if (ctx=="root" && name=="schema_version") {
          if (token !~ /^(0|[1-9][0-9]*)$/) error()
          fields[ctx "." name]=token
          state[depth]="after"; return
        }
        if (token !~ /^"/) error()
        val=unescape(token)
        fields[ctx "." name]=val
        state[depth]="after"
      }
      {
        if (NR>1) error()
        json=$0; pos=1; sz=length(json)
        while (pos<=sz) {
          c=substr(json,pos,1)
          if (c ~ /[ \t\r]/) { pos++; continue }
          start=pos
          if (c=="\"") {
            esc=0; pos++
            while (pos<=sz) {
              c=substr(json,pos,1)
              if (!esc && c=="\"") break
              if (!esc && c=="\\") esc=1; else esc=0
              pos++
            }
            if (pos>sz) error()
            pos++
          } else if (c ~ /[][{}:,]/) pos++
          else while (pos<=sz && substr(json,pos,1) !~ /[ \t\r]|[][{}:,]/) pos++
          consume(substr(json,start,pos-start))
        }
      }
      END {
        if (invalid || !started || depth || !closed) exit 1
        if (fields["root.schema_version"] != "1") exit 1
        if (mode=="installed") {
          if (fields["root.status"] != "installed") exit 1
          if (fields["root.channel"] != expected_channel) exit 1
          if (fields["root.tag"] != expected_tag) exit 1
          if (fields["root.version"] != expected_version) exit 1
          if (fields["root.target"] != expected_target) exit 1
          if (fields["root.install_root"] != expected_root) exit 1
          if (fields["root.bin_dir"] != expected_bin) exit 1
          if (fields["root.cli"] != expected_cli) exit 1
          if (next_len != 3 || next_cmd[1] != expected_cli || next_cmd[2] != "init" || next_cmd[3] != "--json") exit 1
          if (index(fields["root.help"], "vibeface init --json") == 0) exit 1
        } else if (mode=="error") {
          if (fields["root.status"] != "error") exit 1
          if (fields["error.code"] != expected_code) exit 1
          if (expected_msg != "" && index(fields["error.message"], expected_msg) == 0) exit 1
          if (expected_action != "" && index(fields["error.action"], expected_action) == 0) exit 1
          if (fields["error.message"] == "" || fields["error.action"] == "") exit 1
        } else exit 1
      }
    ' "$file" || { cat "$file" >&2; fail "self-test: invalid $mode JSON payload"; }
    if command -v python3 >/dev/null 2>&1; then
      python3 -c 'import json, sys; obj = json.load(open(sys.argv[1], encoding="utf-8")); assert isinstance(obj, dict)' "$file" \
        || fail "self-test: python3 rejected $mode JSON payload"
    fi
  }
  expect_json_error() {
    local out_prefix="$1" expected_code="$2" expected_msg="$3" expected_action="$4"
    shift 4
    if bash "$script" "$@" > "$out_prefix.stdout" 2> "$out_prefix.stderr"; then
      fail "self-test: --json $expected_code unexpectedly succeeded"
    fi
    [[ ! -s "$out_prefix.stdout" ]] || fail "self-test: --json $expected_code wrote to stdout"
    assert_installer_json "$out_prefix.stderr" error '' '' '' '' '' '' '' "$expected_code" "$expected_msg" "$expected_action"
  }
  write_releases "cli-v$version:false:true"
  repack_fixture
  case_dir="$test_dir/human-output"
  mkdir "$case_dir"
  bash "$script" --channel hourly --install-root "$case_dir/root" --bin-dir "$case_dir/bin" > "$case_dir/stdout" 2> "$case_dir/stderr"
  [[ ! -s "$case_dir/stderr" ]] || fail 'self-test: human success wrote unexpected stderr'
  awk '
    /^Downloading / { dl=1 }
    /^Installed / { inst=1 }
    /^No node data or services were created\./ { nodata=1 }
    /service install$/ { svc=1 }
    END { exit !(dl && inst && nodata && svc) }
  ' "$case_dir/stdout" || fail 'self-test: human output changed unexpectedly'
  case_dir="$test_dir/json-success"
  mkdir "$case_dir"
  bash "$script" --json --channel hourly --install-root "$case_dir/my root/" --bin-dir "$case_dir/my bin///" > "$case_dir/stdout" 2> "$case_dir/stderr"
  [[ ! -s "$case_dir/stderr" ]] || fail 'self-test: --json success wrote unexpected stderr'
  ! grep -q 'Downloading ' "$case_dir/stdout" || fail 'self-test: --json stdout was contaminated by progress'
  local canonical_root canonical_bin
  canonical_root=$(cd "$case_dir/my root" && pwd -P)
  canonical_bin=$(cd "$case_dir/my bin" && pwd -P)
  assert_installer_json "$case_dir/stdout" installed hourly "cli-v$version" "$version" "$target" "$canonical_root" "$canonical_bin" "$canonical_bin/vibeface"
  [[ $("$canonical_bin/vibeface" --version) == "vibeface $version" ]] || fail 'self-test: --json installed CLI did not run'
  [[ ! -e "$canonical_root/.install-lock" ]] || fail 'self-test: --json left .install-lock behind'
  printf 'preserved-sentinel\n' > "$canonical_root/current/sentinel.txt"
  : > "$fixture/lookups"
  expect_json_error "$case_dir/occupied" already_installed 'current already exists' 'vibeface update apply' \
    --json --channel hourly --install-root "$case_dir/my root" --bin-dir "$case_dir/my bin"
  [[ $(readlink "$canonical_root/current") == "releases/$version" ]] || fail 'self-test: --json occupied re-run changed current link'
  [[ $(cat "$canonical_root/current/sentinel.txt") == 'preserved-sentinel' ]] || fail 'self-test: --json occupied re-run changed installed data'
  [[ ! -s "$fixture/lookups" ]] || fail 'self-test: --json occupied re-run performed network lookups'
  case_dir="$test_dir/json-bin-conflict"
  mkdir -p "$case_dir/bin"
  printf 'keep-bin\n' > "$case_dir/bin/vibeface"
  expect_json_error "$case_dir/run" already_installed 'already exists in the bin directory' 'vibeface update apply' \
    --json --channel hourly --install-root "$case_dir/root" --bin-dir "$case_dir/bin"
  [[ $(cat "$case_dir/bin/vibeface") == 'keep-bin' && ! -e "$case_dir/root" ]] || fail 'self-test: --json bin conflict modified disk'
  case_dir="$test_dir/json-locked"
  mkdir -p "$case_dir/root/.install-lock" "$case_dir/bin"
  expect_json_error "$case_dir/run" install_locked 'another installer is active' 'Wait for the other installer' \
    --json --channel hourly --install-root "$case_dir/root" --bin-dir "$case_dir/bin"
  [[ -d "$case_dir/root/.install-lock" && ! -e "$case_dir/root/current" ]] || fail 'self-test: --json lock failure disturbed lock or created current'
  case_dir="$test_dir/json-checksum-fail"
  mkdir "$case_dir"
  printf '%064d  %s.tar.gz\n' 0 "$package" > "$fixture/checksum"
  expect_json_error "$case_dir/run" integrity_error 'completion manifest digest' 'Nothing was installed' \
    --json --channel hourly --install-root "$case_dir/root" --bin-dir "$case_dir/bin"
  ! grep -q 'Downloading ' "$case_dir/run.stderr" || fail 'self-test: --json checksum stderr was contaminated by progress'
  [[ ! -e "$case_dir/root/current" && ! -L "$case_dir/root/current" ]] || fail 'self-test: --json checksum failure activated release'
  repack_fixture
  case_dir="$test_dir/json-invalid-args"
  mkdir "$case_dir"
  expect_json_error "$case_dir/unknown" invalid_arguments 'unknown argument: --token' '--install-root' \
    --token=secret-cred-value-999 --json
  ! grep -q 'secret-cred-value-999' "$case_dir/unknown.stderr" || fail 'self-test: --json error leaked flag value'
  expect_json_error "$case_dir/missing" invalid_arguments 'Specify --install-root and --bin-dir explicitly.' '--install-root' \
    --json
  case_dir="$test_dir/path-guards"
  mkdir -p "$case_dir/real-root" "$case_dir/real-bin" "$case_dir/nested-root" "$case_dir/real-releases"
  ln -s "$case_dir/real-root" "$case_dir/link-root"
  ln -s "$case_dir/real-bin" "$case_dir/link-bin"
  ln -s "$case_dir/missing-target" "$case_dir/dangling-root"
  ln -s "$case_dir/real-releases" "$case_dir/nested-root/releases"
  : > "$fixture/lookups"
  expect_json_error "$case_dir/link-root-slash" unsafe_path 'must not be symbolic links' 'non-symlink' \
    --json --channel hourly --install-root "$case_dir/link-root/" --bin-dir "$case_dir/real-bin"
  expect_json_error "$case_dir/link-root-slashes" unsafe_path 'must not be symbolic links' 'non-symlink' \
    --json --channel hourly --install-root "$case_dir/link-root///" --bin-dir "$case_dir/real-bin"
  expect_json_error "$case_dir/link-bin-slash" unsafe_path 'must not be symbolic links' 'non-symlink' \
    --json --channel hourly --install-root "$case_dir/real-root" --bin-dir "$case_dir/link-bin/"
  expect_json_error "$case_dir/dangling-slash" unsafe_path 'must not be symbolic links' 'non-symlink' \
    --json --channel hourly --install-root "$case_dir/dangling-root/" --bin-dir "$case_dir/real-bin"
  expect_json_error "$case_dir/releases-link" unsafe_path 'must not be symbolic links' 'non-symlink' \
    --json --channel hourly --install-root "$case_dir/nested-root" --bin-dir "$case_dir/real-bin"
  expect_json_error "$case_dir/dot-segment" invalid_arguments 'without dot segments' '--install-root' \
    --json --channel hourly --install-root "$case_dir/link-root/." --bin-dir "$case_dir/real-bin"
  expect_json_error "$case_dir/dotdot-segment" invalid_arguments 'without dot segments' '--install-root' \
    --json --channel hourly --install-root "$case_dir/real-root/../other" --bin-dir "$case_dir/real-bin"
  expect_json_error "$case_dir/fs-root" unsafe_path 'filesystem root' 'non-symlink' \
    --json --channel hourly --install-root / --bin-dir "$case_dir/real-bin"
  expect_json_error "$case_dir/fs-root-slashes" unsafe_path 'filesystem root' 'non-symlink' \
    --json --channel hourly --install-root '///' --bin-dir "$case_dir/real-bin"
  [[ ! -s "$fixture/lookups" ]] || fail 'self-test: path guard failure reached network'
  [[ ! -e "$case_dir/real-root/current" && ! -e "$case_dir/real-root/releases" ]] || fail 'self-test: symlink guard touched target directory'
  printf 'not a directory\n' > "$case_dir/not-a-dir"
  if TMPDIR="$case_dir/not-a-dir" bash "$script" --json --channel hourly --install-root "$case_dir/scratch-root" --bin-dir "$case_dir/scratch-bin" > "$case_dir/scratch.stdout" 2> "$case_dir/scratch.stderr"; then
    fail 'self-test: --json scratch failure unexpectedly succeeded'
  fi
  [[ ! -s "$case_dir/scratch.stdout" ]] || fail 'self-test: --json scratch failure wrote to stdout'
  assert_installer_json "$case_dir/scratch.stderr" error '' '' '' '' '' '' '' install_failed 'cannot create temporary directory' 'Check directory permissions'
  service_self_test "$(dirname "$script")/scripts/install-node-service.sh" "$test_dir/service"
  printf 'Public installer self-test passed: tag discovery, bounded lookups, independent CLI/Core/App pins, closed manifests, contracts, channels, SHA256, layout, paths, progressive completion, JSON mode and existing-install protection.\n'
)

if [[ ${BASH_SOURCE[0]:-$0} == "$0" ]]; then
  if [[ ${1:-} == --self-test ]]; then
    [[ $# == 1 ]] || fail '--self-test does not accept other arguments'
    self_test
  else
    install_release "$@"
  fi
fi
