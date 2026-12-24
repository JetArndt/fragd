// FRAGD desktop host (C++17).
//
// Responsibilities of this file:
//  - create the native window and system WebView (webview/webview),
//  - expose a tiny native bridge to the HTML/CSS/JS interface,
//  - own native file/folder pickers and reveal-in-file-manager actions,
//  - hand configuration and JSON commands to the C bridge / Rust engine.
//
// It deliberately contains no networking, crypto or transfer logic.

#ifndef NOMINMAX
#define NOMINMAX
#endif
#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif

#include "webview/webview.h"
#include "fragd_bridge.h"

#include <algorithm>
#include <atomic>
#include <cctype>
#include <cerrno>
#include <chrono>
#include <climits>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <set>
#include <string>
#include <system_error>
#include <thread>
#include <vector>

#ifdef _WIN32
#include <windows.h>
#include <commdlg.h>
#include <dwmapi.h>
#include <objbase.h>
#include <shellapi.h>
#include <shobjidl.h>
#else
#include <sys/wait.h>
#include <unistd.h>
#endif

#if defined(__APPLE__)
#include <mach-o/dyld.h>
#endif

#ifndef FRAGD_DEV_WEB_DIR
#define FRAGD_DEV_WEB_DIR ""
#endif
#ifndef FRAGD_VERSION
#define FRAGD_VERSION "0.1.0"
#endif

namespace fs = std::filesystem;

namespace {

// ---------------------------------------------------------------------------
// Small text / JSON helpers
// ---------------------------------------------------------------------------

std::string json_quote(const std::string &value) {
  std::string out;
  out.reserve(value.size() + 8);
  out.push_back('"');
  for (unsigned char c : value) {
    switch (c) {
    case '"':
      out += "\\\"";
      break;
    case '\\':
      out += "\\\\";
      break;
    case '\b':
      out += "\\b";
      break;
    case '\f':
      out += "\\f";
      break;
    case '\n':
      out += "\\n";
      break;
    case '\r':
      out += "\\r";
      break;
    case '\t':
      out += "\\t";
      break;
    default:
      if (c < 0x20) {
        char buffer[8];
        std::snprintf(buffer, sizeof(buffer), "\\u%04x", c);
        out += buffer;
      } else {
        out.push_back(static_cast<char>(c));
      }
    }
  }
  out.push_back('"');
  return out;
}

void append_utf8(std::string &out, uint32_t cp) {
  if (cp <= 0x7F) {
    out.push_back(static_cast<char>(cp));
  } else if (cp <= 0x7FF) {
    out.push_back(static_cast<char>(0xC0 | (cp >> 6)));
    out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
  } else if (cp <= 0xFFFF) {
    out.push_back(static_cast<char>(0xE0 | (cp >> 12)));
    out.push_back(static_cast<char>(0x80 | ((cp >> 6) & 0x3F)));
    out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
  } else {
    out.push_back(static_cast<char>(0xF0 | (cp >> 18)));
    out.push_back(static_cast<char>(0x80 | ((cp >> 12) & 0x3F)));
    out.push_back(static_cast<char>(0x80 | ((cp >> 6) & 0x3F)));
    out.push_back(static_cast<char>(0x80 | (cp & 0x3F)));
  }
}

bool parse_hex4(const std::string &text, size_t pos, uint32_t &value) {
  if (pos + 4 > text.size()) {
    return false;
  }
  value = 0;
  for (size_t i = 0; i < 4; ++i) {
    char c = text[pos + i];
    value <<= 4;
    if (c >= '0' && c <= '9') {
      value |= static_cast<uint32_t>(c - '0');
    } else if (c >= 'a' && c <= 'f') {
      value |= static_cast<uint32_t>(c - 'a' + 10);
    } else if (c >= 'A' && c <= 'F') {
      value |= static_cast<uint32_t>(c - 'A' + 10);
    } else {
      return false;
    }
  }
  return true;
}

// Parse one JSON string literal starting at text[pos] (which must be '"').
bool parse_json_string(const std::string &text, size_t &pos, std::string &out) {
  if (pos >= text.size() || text[pos] != '"') {
    return false;
  }
  ++pos;
  out.clear();
  while (pos < text.size()) {
    unsigned char c = static_cast<unsigned char>(text[pos++]);
    if (c == '"') {
      return true;
    }
    if (c != '\\') {
      out.push_back(static_cast<char>(c));
      continue;
    }
    if (pos >= text.size()) {
      return false;
    }
    char esc = text[pos++];
    switch (esc) {
    case '"':
      out.push_back('"');
      break;
    case '\\':
      out.push_back('\\');
      break;
    case '/':
      out.push_back('/');
      break;
    case 'b':
      out.push_back('\b');
      break;
    case 'f':
      out.push_back('\f');
      break;
    case 'n':
      out.push_back('\n');
      break;
    case 'r':
      out.push_back('\r');
      break;
    case 't':
      out.push_back('\t');
      break;
    case 'u': {
      uint32_t cp = 0;
      if (!parse_hex4(text, pos, cp)) {
        return false;
      }
      pos += 4;
      if (cp >= 0xD800 && cp <= 0xDBFF) {
        uint32_t low = 0;
        if (pos + 6 > text.size() || text[pos] != '\\' || text[pos + 1] != 'u' ||
            !parse_hex4(text, pos + 2, low) || low < 0xDC00 || low > 0xDFFF) {
          return false;
        }
        pos += 6;
        cp = 0x10000 + ((cp - 0xD800) << 10) + (low - 0xDC00);
      } else if (cp >= 0xDC00 && cp <= 0xDFFF) {
        return false;
      }
      append_utf8(out, cp);
      break;
    }
    default:
      return false;
    }
  }
  return false;
}

// WebView bindings deliver arguments as a JSON array: ["argument"].
std::string first_binding_string(const std::string &request) {
  size_t pos = 0;
  while (pos < request.size() && std::isspace(static_cast<unsigned char>(request[pos]))) {
    ++pos;
  }
  if (pos >= request.size() || request[pos] != '[') {
    return std::string();
  }
  ++pos;
  while (pos < request.size() && std::isspace(static_cast<unsigned char>(request[pos]))) {
    ++pos;
  }
  std::string out;
  if (!parse_json_string(request, pos, out)) {
    return std::string();
  }
  return out;
}

std::string path_to_utf8(const fs::path &path) {
#if defined(__cpp_char8_t)
  const std::u8string value = path.u8string();
  return std::string(reinterpret_cast<const char *>(value.data()), value.size());
#else
  return path.u8string();
#endif
}

fs::path path_from_utf8(const std::string &text) {
#if defined(__cpp_char8_t)
  std::u8string value;
  value.reserve(text.size());
  for (unsigned char c : text) {
    value.push_back(static_cast<char8_t>(c));
  }
  return fs::path(value);
#else
  return fs::u8path(text);
#endif
}

std::string env_utf8(const char *name) {
#ifdef _WIN32
  std::wstring wide_name;
  for (const char *p = name; *p; ++p) {
    wide_name.push_back(static_cast<wchar_t>(static_cast<unsigned char>(*p)));
  }
  wchar_t *value = nullptr;
  size_t length = 0;
  if (_wdupenv_s(&value, &length, wide_name.c_str()) != 0 || value == nullptr) {
    return std::string();
  }
  int size = WideCharToMultiByte(CP_UTF8, 0, value, -1, nullptr, 0, nullptr, nullptr);
  std::string out;
  if (size > 1) {
    out.assign(static_cast<size_t>(size - 1), '\0');
    WideCharToMultiByte(CP_UTF8, 0, value, -1, out.data(), size, nullptr, nullptr);
  }
  std::free(value);
  return out;
#else
  const char *value = std::getenv(name);
  return value != nullptr ? std::string(value) : std::string();
#endif
}

std::string trim_whitespace(const std::string &value) {
  size_t start = 0;
  size_t end = value.size();
  while (start < end && std::isspace(static_cast<unsigned char>(value[start]))) {
    ++start;
  }
  while (end > start && std::isspace(static_cast<unsigned char>(value[end - 1]))) {
    --end;
  }
  return value.substr(start, end - start);
}

bool env_flag(const char *name) {
  std::string value = trim_whitespace(env_utf8(name));
  std::transform(value.begin(), value.end(), value.begin(), [](unsigned char c) {
    return static_cast<char>(std::tolower(c));
  });
  return value == "1" || value == "true" || value == "yes" || value == "on";
}

// ---------------------------------------------------------------------------
// Platform helpers
// ---------------------------------------------------------------------------

#ifdef _WIN32
std::wstring utf8_to_wide(const std::string &text);
#endif

void show_error_dialog(const std::string &title, const std::string &message) {
#ifdef _WIN32
  std::wstring wtitle = utf8_to_wide(title);
  std::wstring wmessage = utf8_to_wide(message);
  MessageBoxW(nullptr, wmessage.c_str(), wtitle.c_str(), MB_OK | MB_ICONERROR);
#else
  std::fprintf(stderr, "%s: %s\n", title.c_str(), message.c_str());
#endif
}

std::string executable_dir() {
#ifdef _WIN32
  std::vector<wchar_t> buffer(1024);
  for (;;) {
    DWORD length = GetModuleFileNameW(nullptr, buffer.data(), static_cast<DWORD>(buffer.size()));
    if (length == 0) {
      return std::string();
    }
    if (length < buffer.size() - 1) {
      return path_to_utf8(fs::path(std::wstring(buffer.data(), length)).parent_path());
    }
    buffer.resize(buffer.size() * 2);
  }
#elif defined(__APPLE__)
  uint32_t size = 0;
  _NSGetExecutablePath(nullptr, &size);
  std::vector<char> buffer(size + 1, '\0');
  if (_NSGetExecutablePath(buffer.data(), &size) != 0) {
    return std::string();
  }
  std::error_code ec;
  fs::path canonical = fs::weakly_canonical(fs::path(buffer.data()), ec);
  return path_to_utf8((ec ? fs::path(buffer.data()) : canonical).parent_path());
#else
  std::vector<char> buffer(4096, '\0');
  ssize_t length = readlink("/proc/self/exe", buffer.data(), buffer.size() - 1);
  if (length <= 0) {
    return std::string();
  }
  return path_to_utf8(fs::path(std::string(buffer.data(), static_cast<size_t>(length))).parent_path());
#endif
}

std::string file_url_from_path(const fs::path &path) {
  std::error_code ec;
  fs::path absolute = fs::absolute(path, ec);
  if (ec) {
    absolute = path;
  }
  std::string generic = absolute.lexically_normal().generic_u8string();
  std::string url = "file://";
#ifdef _WIN32
  url += "/";
#endif
  static const char *hex = "0123456789ABCDEF";
  for (unsigned char c : generic) {
    if (std::isalnum(c) || c == '-' || c == '.' || c == '_' || c == '~' || c == '/' || c == ':') {
      url.push_back(static_cast<char>(c));
    } else {
      url.push_back('%');
      url.push_back(hex[c >> 4]);
      url.push_back(hex[c & 0x0F]);
    }
  }
  return url;
}

std::string default_data_dir() {
  std::string home = env_utf8("HOME");
  std::string profile = env_utf8("USERPROFILE");
#ifdef _WIN32
  std::string appdata = env_utf8("APPDATA");
  if (!appdata.empty()) {
    return path_to_utf8(path_from_utf8(appdata) / "FRAGD");
  }
  if (!profile.empty()) {
    return path_to_utf8(path_from_utf8(profile) / "AppData" / "Roaming" / "FRAGD");
  }
  return "FRAGD";
#elif defined(__APPLE__)
  if (!home.empty()) {
    return path_to_utf8(path_from_utf8(home) / "Library" / "Application Support" / "FRAGD");
  }
  return "FRAGD";
#else
  std::string xdg = env_utf8("XDG_DATA_HOME");
  if (!xdg.empty()) {
    return path_to_utf8(path_from_utf8(xdg) / "FRAGD");
  }
  if (!home.empty()) {
    return path_to_utf8(path_from_utf8(home) / ".local" / "share" / "FRAGD");
  }
  return "FRAGD";
#endif
}

struct AppOptions {
  std::string server;
  std::string home;
  std::string name;
  bool debug = false;
  bool help = false;
  bool local_flag = false;
  bool local = true;
};

const char *kUsage =
    "FRAGD - File Routing Across General Devices\n\n"
    "Usage: fragd [options]\n\n"
    "Options:\n"
    "  --local                        LAN-only mode (default): automatic local relay discovery\n"
    "  --server <ws://host:port/ws>   Manual relay URL; disables LAN mode (or FRAGD_SERVER_URL)\n"
    "  --home <dir>                   Data folder for device identity (or FRAGD_HOME)\n"
    "  --name <name>                  Device name shown to peers (or FRAGD_DEVICE_NAME)\n"
    "  --debug                        Enable WebView developer tools\n"
    "  -h, --help                     Show this help\n\n"
    "Environment:\n"
    "  FRAGD_HOME, FRAGD_DEVICE_NAME, FRAGD_ANNOUNCE_ADDR, FRAGD_FORCE_RELAY=1,\n"
    "  FRAGD_WEB_DIR, FRAGD_SERVER_URL (manual relay; disables LAN mode)\n";

AppOptions parse_args(const std::vector<std::string> &raw_args) {
  AppOptions options;
  for (size_t i = 1; i < raw_args.size(); ++i) {
    const std::string &arg = raw_args[i];
    if (arg == "--debug") {
      options.debug = true;
    } else if (arg == "--local") {
      options.local_flag = true;
    } else if (arg == "-h" || arg == "--help") {
      options.help = true;
    } else if (arg == "--server" || arg == "--home" || arg == "--name") {
      if (i + 1 >= raw_args.size()) {
        std::fprintf(stderr, "fragd: %s requires a value\n", arg.c_str());
        std::exit(2);
      }
      const std::string &value = raw_args[++i];
      if (arg == "--server") {
        options.server = value;
      } else if (arg == "--home") {
        options.home = value;
      } else {
        options.name = value;
      }
    } else {
      std::fprintf(stderr, "fragd: unknown option '%s'\n", arg.c_str());
      std::exit(2);
    }
  }
  if (options.server.empty()) {
    options.server = env_utf8("FRAGD_SERVER_URL");
  }
  if (options.home.empty()) {
    options.home = env_utf8("FRAGD_HOME");
  }
  if (options.name.empty()) {
    options.name = env_utf8("FRAGD_DEVICE_NAME");
  }
  // LAN mode is the default. An explicit --server or FRAGD_SERVER_URL selects
  // the manual relay mode for advanced setups and tests.
  options.local = options.local_flag || options.server.empty();
  if (options.server.empty()) {
    options.server = "ws://127.0.0.1:8787/ws";
  }
  if (options.home.empty()) {
    options.home = default_data_dir();
  }
  return options;
}

// ---------------------------------------------------------------------------
// Native file and folder pickers
// ---------------------------------------------------------------------------

struct FolderPick {
  bool cancelled = true;
  std::string path;
  std::string error;
};

#ifndef _WIN32
int run_capture(const std::string &command, std::string &output) {
  output.clear();
  FILE *pipe = popen(command.c_str(), "r");
  if (pipe == nullptr) {
    return -1;
  }
  char buffer[4096];
  size_t n = 0;
  while ((n = std::fread(buffer, 1, sizeof(buffer), pipe)) > 0) {
    output.append(buffer, n);
  }
  int status = pclose(pipe);
  if (status == -1) {
    return -1;
  }
  if (WIFEXITED(status)) {
    return WEXITSTATUS(status);
  }
  return -1;
}

std::string trim_trailing_newlines(std::string value) {
  while (!value.empty() && (value.back() == '\n' || value.back() == '\r')) {
    value.pop_back();
  }
  return value;
}

std::vector<std::string> split_output(const std::string &text, char delimiter) {
  std::vector<std::string> parts;
  size_t start = 0;
  while (start <= text.size()) {
    size_t end = text.find(delimiter, start);
    std::string piece = end == std::string::npos ? text.substr(start) : text.substr(start, end - start);
    piece = trim_trailing_newlines(piece);
    if (!piece.empty()) {
      parts.push_back(piece);
    }
    if (end == std::string::npos) {
      break;
    }
    start = end + 1;
  }
  return parts;
}

std::string shell_quote(const std::string &value) {
  std::string out = "'";
  for (char c : value) {
    if (c == '\'') {
      out += "'\\''";
    } else {
      out.push_back(c);
    }
  }
  out.push_back('\'');
  return out;
}
#endif /* !_WIN32 */

#ifdef _WIN32
std::wstring utf8_to_wide(const std::string &text) {
  if (text.empty()) {
    return std::wstring();
  }
  int size = MultiByteToWideChar(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), nullptr, 0);
  if (size <= 0) {
    return std::wstring();
  }
  std::wstring out(static_cast<size_t>(size), L'\0');
  MultiByteToWideChar(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), out.data(), size);
  return out;
}

std::string wide_to_utf8(const std::wstring &text) {
  if (text.empty()) {
    return std::string();
  }
  int size = WideCharToMultiByte(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), nullptr, 0,
                                 nullptr, nullptr);
  if (size <= 0) {
    return std::string();
  }
  std::string out(static_cast<size_t>(size), '\0');
  WideCharToMultiByte(CP_UTF8, 0, text.data(), static_cast<int>(text.size()), out.data(), size, nullptr,
                      nullptr);
  return out;
}

std::vector<std::string> choose_files_native(void *owner, std::string &error) {
  error.clear();
  std::vector<wchar_t> buffer(65536, L'\0');
  OPENFILENAMEW dialog;
  std::memset(&dialog, 0, sizeof(dialog));
  dialog.lStructSize = sizeof(dialog);
  dialog.hwndOwner = static_cast<HWND>(owner);
  dialog.lpstrFilter = L"All files\0*.*\0\0";
  dialog.lpstrFile = buffer.data();
  dialog.nMaxFile = static_cast<DWORD>(buffer.size());
  dialog.lpstrTitle = L"Choose files to send";
  dialog.Flags = OFN_EXPLORER | OFN_ALLOWMULTISELECT | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST |
                 OFN_NOCHANGEDIR | OFN_HIDEREADONLY;

  if (!GetOpenFileNameW(&dialog)) {
    DWORD code = CommDlgExtendedError();
    if (code != 0) {
      char message[96];
      std::snprintf(message, sizeof(message), "The file picker failed (error 0x%08lX).",
                    static_cast<unsigned long>(code));
      error = message;
    }
    return {};
  }

  size_t first_length = wcslen(buffer.data());
  if (first_length + 1 >= buffer.size() || buffer[first_length + 1] == L'\0') {
    return {wide_to_utf8(std::wstring(buffer.data(), first_length))};
  }

  fs::path directory(std::wstring(buffer.data(), first_length));
  std::vector<std::string> files;
  for (size_t pos = first_length + 1; pos < buffer.size() && buffer[pos] != L'\0';) {
    size_t length = wcslen(&buffer[pos]);
    fs::path file = directory / std::wstring(&buffer[pos], length);
    files.push_back(wide_to_utf8(file.wstring()));
    pos += length + 1;
  }
  return files;
}

FolderPick choose_folder_native(void *owner) {
  FolderPick result;
  HRESULT init = CoInitializeEx(nullptr, COINIT_APARTMENTTHREADED);
  bool uninit = SUCCEEDED(init);
  IFileOpenDialog *dialog = nullptr;
  HRESULT hr = CoCreateInstance(CLSID_FileOpenDialog, nullptr, CLSCTX_INPROC_SERVER,
                                IID_PPV_ARGS(&dialog));
  if (FAILED(hr) || dialog == nullptr) {
    result.error = "Could not open the folder picker.";
    if (uninit) {
      CoUninitialize();
    }
    return result;
  }
  DWORD options = 0;
  if (SUCCEEDED(dialog->GetOptions(&options))) {
    dialog->SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST);
  }
  dialog->SetTitle(L"Choose where FRAGD should save incoming files");
  hr = dialog->Show(static_cast<HWND>(owner));
  if (hr == HRESULT_FROM_WIN32(ERROR_CANCELLED)) {
    dialog->Release();
    if (uninit) {
      CoUninitialize();
    }
    return result;
  }
  if (FAILED(hr)) {
    result.error = "Could not open the folder picker.";
    dialog->Release();
    if (uninit) {
      CoUninitialize();
    }
    return result;
  }
  IShellItem *item = nullptr;
  hr = dialog->GetResult(&item);
  if (SUCCEEDED(hr) && item != nullptr) {
    PWSTR path = nullptr;
    hr = item->GetDisplayName(SIGDN_FILESYSPATH, &path);
    if (SUCCEEDED(hr) && path != nullptr) {
      result.path = wide_to_utf8(std::wstring(path));
      result.cancelled = false;
      CoTaskMemFree(path);
    } else {
      result.error = "The selected folder has no filesystem path.";
    }
    item->Release();
  } else {
    result.error = "The folder picker returned no result.";
  }
  dialog->Release();
  if (uninit) {
    CoUninitialize();
  }
  return result;
}

bool open_in_file_manager_native(const std::string &path) {
  std::wstring wide = utf8_to_wide(path);
  HINSTANCE status = ShellExecuteW(nullptr, L"open", wide.c_str(), nullptr, nullptr, SW_SHOWNORMAL);
  return reinterpret_cast<INT_PTR>(status) > 32;
}
#else
std::vector<std::string> choose_files_native(void *owner, std::string &error) {
  (void)owner;
  error.clear();
  std::string output;
#if defined(__APPLE__)
  const char *command =
      "osascript "
      "-e 'set picked to choose file with prompt \"Choose files to send\" with multiple selections allowed' "
      "-e 'set out to \"\"' "
      "-e 'repeat with f in picked' "
      "-e 'set out to out & POSIX path of f & linefeed' "
      "-e 'end repeat' "
      "-e 'return out' 2>/dev/null";
  int status = run_capture(command, output);
  if (status == 127) {
    error = "The macOS file picker (osascript) is unavailable.";
    return {};
  }
  if (status != 0) {
    return {};
  }
  return split_output(output, '\n');
#else
  int status = run_capture(
      "zenity --file-selection --multiple --separator='|' --title='Choose files to send' 2>/dev/null",
      output);
  if (status == 0) {
    return split_output(trim_trailing_newlines(output), '|');
  }
  if (status == 127) {
    output.clear();
    status = run_capture("kdialog --getopenfilename \"$HOME\" --title 'Choose files to send' --multiple "
                         "--separate-output 2>/dev/null",
                         output);
    if (status == 0) {
      return split_output(output, '\n');
    }
    if (status == 127) {
      error = "No file picker found. Install zenity (GNOME) or kdialog (KDE).";
    }
  }
  return {};
#endif
}

FolderPick choose_folder_native(void *owner) {
  (void)owner;
  FolderPick result;
  std::string output;
#if defined(__APPLE__)
  int status = run_capture(
      "osascript -e 'POSIX path of (choose folder with prompt \"Choose where FRAGD should save incoming files\")' 2>/dev/null",
      output);
  if (status == 0) {
    result.path = trim_trailing_newlines(output);
    result.cancelled = result.path.empty();
  } else if (status == 127) {
    result.error = "The macOS folder picker (osascript) is unavailable.";
  }
#else
  int status = run_capture(
      "zenity --file-selection --directory --title='Choose where FRAGD should save incoming files' 2>/dev/null",
      output);
  if (status == 127) {
    output.clear();
    status = run_capture("kdialog --getexistingdirectory \"$HOME\" --title 'Choose where FRAGD should "
                         "save incoming files' 2>/dev/null",
                         output);
    if (status == 127) {
      result.error = "No folder picker found. Install zenity (GNOME) or kdialog (KDE).";
      return result;
    }
  }
  if (status == 0) {
    result.path = trim_trailing_newlines(output);
    result.cancelled = result.path.empty();
  }
#endif
  return result;
}

bool open_in_file_manager_native(const std::string &path) {
#if defined(__APPLE__)
  std::string command = "open " + shell_quote(path) + " >/dev/null 2>&1";
#else
  std::string command = "xdg-open " + shell_quote(path) + " >/dev/null 2>&1";
#endif
  return std::system(command.c_str()) == 0;
}
#endif

std::string file_entries_json(const std::vector<std::string> &paths) {
  if (paths.size() > 2000) {
    return "{\"error\":\"Too many files selected. Choose at most 2000 files per transfer.\"}";
  }
  std::string out = "[";
  bool first = true;
  for (const std::string &raw_path : paths) {
    fs::path path = path_from_utf8(raw_path);
    std::error_code ec;
    if (!fs::is_regular_file(path, ec) || ec) {
      continue;
    }
    uintmax_t size = fs::file_size(path, ec);
    if (ec) {
      continue;
    }
    if (!first) {
      out.push_back(',');
    }
    first = false;
    out += "{\"path\":" + json_quote(path_to_utf8(path));
    out += ",\"name\":" + json_quote(path_to_utf8(path.filename()));
    out += ",\"size\":" + std::to_string(static_cast<uint64_t>(size)) + "}";
  }
  out.push_back(']');
  return out;
}

// ---------------------------------------------------------------------------
// Native incoming-request popup
// ---------------------------------------------------------------------------
//
// The engine can be blocked behind a minimized WebView or a game in fullscreen,
// so incoming requests are announced by a small native topmost window driven by
// a background thread. It polls the C bridge for pending incoming requests.
// Accept opens the native folder picker and only then sends the approval.

#ifdef _WIN32

#ifndef DWMWA_USE_IMMERSIVE_DARK_MODE
#define DWMWA_USE_IMMERSIVE_DARK_MODE 20
#endif
#ifndef DWMWA_BORDER_COLOR
#define DWMWA_BORDER_COLOR 34
#define DWMWA_CAPTION_COLOR 35
#define DWMWA_TEXT_COLOR 36
#define DWMWA_WINDOW_CORNER_PREFERENCE 33
#endif

struct PendingFileInfo {
  std::string name;
  uint64_t size = 0;
};

struct PendingRequestInfo {
  std::string id;
  std::string from;
  std::string name;
  uint64_t total = 0;
  std::vector<PendingFileInfo> files;
};

std::vector<std::string> split_on(const std::string &text, char delimiter) {
  std::vector<std::string> parts;
  size_t start = 0;
  while (start <= text.size()) {
    size_t end = text.find(delimiter, start);
    if (end == std::string::npos) {
      parts.push_back(text.substr(start));
      break;
    }
    parts.push_back(text.substr(start, end - start));
    start = end + 1;
  }
  return parts;
}

uint64_t parse_u64(const std::string &text) {
  return static_cast<uint64_t>(std::strtoull(text.c_str(), nullptr, 10));
}

std::vector<PendingRequestInfo> parse_pending_requests(const std::string &text) {
  std::vector<PendingRequestInfo> requests;
  size_t pos = 0;
  while (pos < text.size()) {
    while (pos < text.size() && text[pos] == '\n') {
      ++pos;
    }
    if (pos >= text.size()) {
      break;
    }
    size_t end = text.find("\n\n", pos);
    std::string block = end == std::string::npos ? text.substr(pos) : text.substr(pos, end - pos);
    pos = end == std::string::npos ? text.size() : end + 2;

    std::vector<std::string> lines;
    size_t line_start = 0;
    while (line_start < block.size()) {
      size_t newline = block.find('\n', line_start);
      if (newline == std::string::npos) {
        lines.push_back(block.substr(line_start));
        break;
      }
      if (newline > line_start) {
        lines.push_back(block.substr(line_start, newline - line_start));
      }
      line_start = newline + 1;
    }
    if (lines.empty()) {
      continue;
    }
    std::vector<std::string> header = split_on(lines[0], '\t');
    if (header.size() < 5 || header[0].empty()) {
      continue;
    }
    PendingRequestInfo request;
    request.id = header[0];
    request.from = header[1];
    request.name = header[2];
    request.total = parse_u64(header[3]);
    size_t file_count = static_cast<size_t>(parse_u64(header[4]));
    for (size_t i = 1; i < lines.size() && request.files.size() < file_count; ++i) {
      std::vector<std::string> fields = split_on(lines[i], '\t');
      if (fields.size() < 2) {
        continue;
      }
      request.files.push_back(PendingFileInfo{fields[0], parse_u64(fields[1])});
    }
    requests.push_back(std::move(request));
  }
  return requests;
}

bool pending_request_exists(fragd_bridge *bridge, const std::string &id) {
  char *raw = fragd_bridge_pending_requests(bridge);
  if (raw == nullptr) {
    return false;
  }
  bool found = false;
  for (const PendingRequestInfo &request : parse_pending_requests(std::string(raw))) {
    if (request.id == id) {
      found = true;
      break;
    }
  }
  fragd_bridge_free_string(raw);
  return found;
}

std::string format_size_ui(uint64_t bytes) {
  if (bytes < 1024) {
    return std::to_string(bytes) + " B";
  }
  static const char *units[] = {"KB", "MB", "GB", "TB"};
  double value = static_cast<double>(bytes);
  int unit = -1;
  do {
    value /= 1024.0;
    ++unit;
  } while (value >= 1024.0 && unit < 3);
  char buffer[64];
  std::snprintf(buffer, sizeof(buffer), value >= 10.0 ? "%.1f %s" : "%.2f %s", value, units[unit]);
  std::string text(buffer);
  size_t unit_pos = text.find(' ');
  std::string number = text.substr(0, unit_pos);
  while (!number.empty() && number.back() == '0') {
    number.pop_back();
  }
  if (!number.empty() && number.back() == '.') {
    number.pop_back();
  }
  return number + text.substr(unit_pos);
}

UINT window_dpi(HWND hwnd) {
  using GetDpiForWindowFn = UINT(WINAPI *)(HWND);
  static GetDpiForWindowFn fn = reinterpret_cast<GetDpiForWindowFn>(
      reinterpret_cast<void *>(GetProcAddress(GetModuleHandleW(L"user32.dll"), "GetDpiForWindow")));
  if (fn != nullptr && hwnd != nullptr) {
    UINT dpi = fn(hwnd);
    if (dpi != 0) {
      return dpi;
    }
  }
  HDC dc = GetDC(nullptr);
  int dpi = dc != nullptr ? GetDeviceCaps(dc, LOGPIXELSX) : 96;
  if (dc != nullptr) {
    ReleaseDC(nullptr, dc);
  }
  return dpi > 0 ? static_cast<UINT>(dpi) : 96;
}

constexpr wchar_t kPopupClass[] = L"FragdIncomingPopup";
constexpr int kPopupAcceptId = 301;
constexpr int kPopupDeclineId = 302;
constexpr UINT_PTR kPopupStaleTimer = 1;
constexpr COLORREF kPopupBg = RGB(16, 16, 16);
constexpr COLORREF kPopupBorder = RGB(38, 38, 38);
constexpr COLORREF kPopupText = RGB(242, 242, 242);
constexpr COLORREF kPopupDim = RGB(160, 160, 160);
constexpr COLORREF kPopupFaint = RGB(126, 126, 126);
constexpr COLORREF kPopupBrand = RGB(184, 184, 184);
constexpr COLORREF kPopupAccent = RGB(125, 151, 184);
constexpr COLORREF kPopupAccentDown = RGB(108, 134, 167);
constexpr COLORREF kPopupAccentText = RGB(15, 15, 15);
constexpr COLORREF kPopupDecline = RGB(37, 37, 37);
constexpr COLORREF kPopupDeclineDown = RGB(27, 27, 27);
constexpr COLORREF kPopupDeclineText = RGB(244, 168, 168);

struct PopupWindowState {
  PendingRequestInfo request;
  fragd_bridge *bridge = nullptr;
  int choice = 0; // 0 = later/closed, 1 = accept, 2 = decline
  HWND hwnd = nullptr;
  HWND accept_button = nullptr;
  HWND decline_button = nullptr;
  HFONT font_brand = nullptr;
  HFONT font_title = nullptr;
  HFONT font_body = nullptr;
  HFONT font_button = nullptr;
  UINT dpi = 96;
  int width = 0;
  int height = 0;
  int rows = 0;
  RECT close_rect{};
};

HFONT make_ui_font(int pixel_height, int weight, UINT dpi) {
  return CreateFontW(-MulDiv(pixel_height, static_cast<int>(dpi), 96), 0, 0, 0, weight, FALSE, FALSE,
                     FALSE, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS,
                     CLEARTYPE_QUALITY, DEFAULT_PITCH | FF_DONTCARE, L"Segoe UI");
}

int popup_row_count(size_t file_count) {
  if (file_count == 0) {
    return 1;
  }
  return file_count > 5 ? 5 : static_cast<int>(file_count);
}

void popup_destroy_fonts(PopupWindowState *state) {
  if (state->font_brand != nullptr) {
    DeleteObject(state->font_brand);
    state->font_brand = nullptr;
  }
  if (state->font_title != nullptr) {
    DeleteObject(state->font_title);
    state->font_title = nullptr;
  }
  if (state->font_body != nullptr) {
    DeleteObject(state->font_body);
    state->font_body = nullptr;
  }
  if (state->font_button != nullptr) {
    DeleteObject(state->font_button);
    state->font_button = nullptr;
  }
}

void popup_layout(PopupWindowState *state) {
  int scale = static_cast<int>(state->dpi);
  auto S = [scale](int value) { return MulDiv(value, scale, 96); };
  RECT client{};
  GetClientRect(state->hwnd, &client);
  state->width = client.right - client.left;
  state->height = client.bottom - client.top;
  int accept_width = S(96);
  int decline_width = S(96);
  int gap = S(6);
  int button_height = S(36);
  int pad = S(22);
  int button_y = state->height - S(18) - button_height;
  int accept_x = state->width - pad - accept_width;
  int decline_x = accept_x - gap - decline_width;
  state->close_rect.left = state->width - S(40);
  state->close_rect.top = S(4);
  state->close_rect.right = state->width - S(2);
  state->close_rect.bottom = S(38);
  if (state->decline_button != nullptr) {
    MoveWindow(state->decline_button, decline_x, button_y, decline_width, button_height, TRUE);
  }
  if (state->accept_button != nullptr) {
    MoveWindow(state->accept_button, accept_x, button_y, accept_width, button_height, TRUE);
  }
}

void popup_paint(HWND hwnd, PopupWindowState *state) {
  PAINTSTRUCT ps;
  HDC hdc = BeginPaint(hwnd, &ps);
  RECT client{};
  GetClientRect(hwnd, &client);
  HBRUSH background = CreateSolidBrush(kPopupBg);
  FillRect(hdc, &client, background);
  DeleteObject(background);
  SetBkMode(hdc, TRANSPARENT);

  int scale = static_cast<int>(state->dpi);
  auto S = [scale](int value) { return MulDiv(value, scale, 96); };
  int pad = S(20);
  int right = client.right - pad;

  // Title row: FRAGD wordmark and close cross are part of the card itself.
  SelectObject(hdc, state->font_brand);
  SetTextColor(hdc, kPopupBrand);
  RECT brand{pad, S(8), right - S(40), S(30)};
  DrawTextW(hdc, L"FRAGD", -1, &brand,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);

  int cross_x = state->width - S(20);
  int cross_y = S(19);
  int arm = S(5);
  HPEN cross_pen = CreatePen(PS_SOLID, S(2), kPopupDim);
  HGDIOBJ previous_pen = SelectObject(hdc, cross_pen);
  MoveToEx(hdc, cross_x - arm, cross_y - arm, nullptr);
  LineTo(hdc, cross_x + arm, cross_y + arm);
  MoveToEx(hdc, cross_x + arm, cross_y - arm, nullptr);
  LineTo(hdc, cross_x - arm, cross_y + arm);
  SelectObject(hdc, previous_pen);
  DeleteObject(cross_pen);

  // Sender name.
  std::wstring sender = utf8_to_wide(state->request.name);
  if (sender.empty()) {
    sender = L"Unknown device";
  }
  SelectObject(hdc, state->font_title);
  SetTextColor(hdc, kPopupText);
  RECT title{pad, S(43), right, S(75)};
  DrawTextW(hdc, sender.c_str(), -1, &title,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);

  // Code and plain summary line.
  std::wstring code = utf8_to_wide(state->request.from);
  size_t count = state->request.files.size();
  std::wstring subtitle = code + L"  \u00b7  wants to send " + std::to_wstring(count) +
                          (count == 1 ? L" file  \u00b7  " : L" files  \u00b7  ") +
                          utf8_to_wide(format_size_ui(state->request.total));
  SelectObject(hdc, state->font_body);
  SetTextColor(hdc, kPopupDim);
  RECT sub_rect{pad, S(78), right, S(100)};
  DrawTextW(hdc, subtitle.c_str(), -1, &sub_rect,
            DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);

  // File rows (up to four names plus an overflow row).
  int y = S(118);
  int row_height = S(24);
  SelectObject(hdc, state->font_body);
  for (int row = 0; row < state->rows; ++row) {
    bool overflow = state->request.files.size() > 5 && row == 4;
    if (overflow) {
      std::wstring more = L"+" + std::to_wstring(state->request.files.size() - 4) + L" more files";
      SetTextColor(hdc, kPopupFaint);
      RECT row_rect{pad, y, right, y + row_height};
      DrawTextW(hdc, more.c_str(), -1, &row_rect,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
    } else if (row < static_cast<int>(state->request.files.size())) {
      const PendingFileInfo &file = state->request.files[row];
      std::wstring size_text = utf8_to_wide(format_size_ui(file.size));
      RECT size_rect{right - S(96), y, right, y + row_height};
      SetTextColor(hdc, kPopupFaint);
      DrawTextW(hdc, size_text.c_str(), -1, &size_rect,
                DT_RIGHT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
      std::wstring name = utf8_to_wide(file.name);
      RECT name_rect{pad, y, right - S(104), y + row_height};
      SetTextColor(hdc, RGB(224, 224, 224));
      DrawTextW(hdc, name.c_str(), -1, &name_rect,
                DT_LEFT | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS | DT_NOPREFIX);
    }
    y += row_height;
  }

  EndPaint(hwnd, &ps);
}

LRESULT popup_draw_item(PopupWindowState *state, const DRAWITEMSTRUCT *item) {
  if (item == nullptr || (item->CtlID != kPopupAcceptId && item->CtlID != kPopupDeclineId)) {
    return FALSE;
  }
  bool accept = item->CtlID == kPopupAcceptId;
  bool pressed = (item->itemState & ODS_SELECTED) != 0;
  COLORREF fill = accept ? (pressed ? kPopupAccentDown : kPopupAccent)
                         : (pressed ? kPopupDeclineDown : kPopupDecline);
  // Paint the corners outside the rounded button with the card background so
  // the system button face never shows through.
  HBRUSH backdrop = CreateSolidBrush(kPopupBg);
  FillRect(item->hDC, &item->rcItem, backdrop);
  DeleteObject(backdrop);
  int radius = MulDiv(8, static_cast<int>(state->dpi), 96);
  HBRUSH brush = CreateSolidBrush(fill);
  HGDIOBJ old_brush = SelectObject(item->hDC, brush);
  HGDIOBJ old_pen = SelectObject(item->hDC, GetStockObject(NULL_PEN));
  RoundRect(item->hDC, item->rcItem.left, item->rcItem.top, item->rcItem.right, item->rcItem.bottom,
            radius * 2, radius * 2);
  SelectObject(item->hDC, old_pen);
  SelectObject(item->hDC, old_brush);
  DeleteObject(brush);

  wchar_t label[32] = {0};
  GetWindowTextW(item->hwndItem, label, 32);
  SelectObject(item->hDC, state->font_button);
  SetBkMode(item->hDC, TRANSPARENT);
  SetTextColor(item->hDC, accept ? kPopupAccentText : kPopupDeclineText);
  RECT text_rect = item->rcItem;
  DrawTextW(item->hDC, label, -1, &text_rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
  return TRUE;
}

LRESULT CALLBACK popup_window_proc(HWND hwnd, UINT message, WPARAM w_param, LPARAM l_param) {
  PopupWindowState *state =
      reinterpret_cast<PopupWindowState *>(GetWindowLongPtrW(hwnd, GWLP_USERDATA));
  switch (message) {
  case WM_NCCREATE: {
    auto *create = reinterpret_cast<CREATESTRUCTW *>(l_param);
    state = static_cast<PopupWindowState *>(create->lpCreateParams);
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(state));
    return DefWindowProcW(hwnd, message, w_param, l_param);
  }
  case WM_CREATE: {
    if (state == nullptr) {
      return -1;
    }
    state->hwnd = hwnd;
    state->dpi = window_dpi(hwnd);
    state->rows = popup_row_count(state->request.files.size());
    state->font_brand = make_ui_font(13, FW_BOLD, state->dpi);
    state->font_title = make_ui_font(23, FW_BOLD, state->dpi);
    state->font_body = make_ui_font(14, FW_NORMAL, state->dpi);
    state->font_button = make_ui_font(18, FW_BOLD, state->dpi);
    state->decline_button = CreateWindowExW(
        0, L"BUTTON", L"Decline", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW, 0, 0, 10, 10,
        hwnd, reinterpret_cast<HMENU>(static_cast<INT_PTR>(kPopupDeclineId)),
        GetModuleHandleW(nullptr), nullptr);
    state->accept_button = CreateWindowExW(
        0, L"BUTTON", L"Accept", WS_CHILD | WS_VISIBLE | WS_TABSTOP | BS_OWNERDRAW, 0, 0, 10, 10,
        hwnd, reinterpret_cast<HMENU>(static_cast<INT_PTR>(kPopupAcceptId)),
        GetModuleHandleW(nullptr), nullptr);
    popup_layout(state);
    SetTimer(hwnd, kPopupStaleTimer, 400, nullptr);
    return 0;
  }
  case WM_ERASEBKGND:
    return 1;
  case WM_PAINT:
    if (state != nullptr) {
      popup_paint(hwnd, state);
      return 0;
    }
    break;
  case WM_DRAWITEM:
    return popup_draw_item(state, reinterpret_cast<const DRAWITEMSTRUCT *>(l_param));
  case WM_COMMAND:
    if (state != nullptr && HIWORD(w_param) == BN_CLICKED) {
      if (LOWORD(w_param) == kPopupAcceptId) {
        state->choice = 1;
        DestroyWindow(hwnd);
        return 0;
      }
      if (LOWORD(w_param) == kPopupDeclineId) {
        state->choice = 2;
        DestroyWindow(hwnd);
        return 0;
      }
    }
    break;
  case WM_NCHITTEST: {
    if (state != nullptr) {
      POINT point{static_cast<short>(LOWORD(l_param)), static_cast<short>(HIWORD(l_param))};
      ScreenToClient(hwnd, &point);
      if (PtInRect(&state->close_rect, point)) {
        return HTCLIENT;
      }
    }
    return HTCAPTION; // Drag the borderless card from its background.
  }
  case WM_LBUTTONDOWN: {
    if (state != nullptr) {
      POINT point{static_cast<short>(LOWORD(l_param)), static_cast<short>(HIWORD(l_param))};
      if (PtInRect(&state->close_rect, point)) {
        state->choice = 0;
        DestroyWindow(hwnd);
        return 0;
      }
    }
    break;
  }
  case WM_TIMER:
    if (state != nullptr && w_param == kPopupStaleTimer) {
      if (!pending_request_exists(state->bridge, state->request.id)) {
        state->choice = 0;
        DestroyWindow(hwnd);
      }
      return 0;
    }
    break;
  case WM_CLOSE:
    if (state != nullptr) {
      state->choice = 0;
    }
    DestroyWindow(hwnd);
    return 0;
  case WM_DESTROY:
    KillTimer(hwnd, kPopupStaleTimer);
    PostQuitMessage(0);
    return 0;
  default:
    break;
  }
  return DefWindowProcW(hwnd, message, w_param, l_param);
}

int show_incoming_popup(fragd_bridge *bridge, HWND owner, const PendingRequestInfo &request,
                        std::atomic<void *> &popup_slot) {
  static bool class_registered = false;
  HINSTANCE instance = GetModuleHandleW(nullptr);
  if (!class_registered) {
    WNDCLASSEXW window_class{};
    window_class.cbSize = sizeof(window_class);
    window_class.lpfnWndProc = popup_window_proc;
    window_class.hInstance = instance;
    window_class.hCursor = LoadCursorW(nullptr, MAKEINTRESOURCEW(32512)); // IDC_ARROW
    window_class.lpszClassName = kPopupClass;
    if (RegisterClassExW(&window_class) == 0) {
      return 0;
    }
    class_registered = true;
  }

  PopupWindowState state;
  state.request = request;
  state.bridge = bridge;
  state.dpi = window_dpi(owner);
  state.rows = popup_row_count(request.files.size());

  DWORD style = WS_POPUP;
  DWORD ex_style = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
  int scale = static_cast<int>(state.dpi);
  int width = MulDiv(444, scale, 96);
  int height = MulDiv(198 + state.rows * 24, scale, 96);

  RECT work{};
  SystemParametersInfoW(SPI_GETWORKAREA, 0, &work, 0);
  int margin = MulDiv(20, scale, 96);
  int x = work.right - width - margin;
  int y = work.bottom - height - margin;
  if (x < work.left) {
    x = work.left;
  }
  if (y < work.top) {
    y = work.top;
  }

  HWND hwnd = CreateWindowExW(ex_style, kPopupClass, L"FRAGD", style, x, y, width, height, nullptr,
                              nullptr, instance, &state);
  if (hwnd == nullptr) {
    popup_destroy_fonts(&state);
    return 0;
  }
  popup_slot.store(hwnd);

  BOOL dark = TRUE;
  DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark, sizeof(dark));
  COLORREF border_color = kPopupBorder;
  DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &border_color, sizeof(border_color));
  DWORD corner_preference = 2; // DWMWCP_ROUND on Windows 11; ignored on older Windows.
  DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &corner_preference,
                        sizeof(corner_preference));
  // Rounded region so the borderless card also has soft corners on Windows 10.
  int corner = MulDiv(14, scale, 96);
  HRGN region = CreateRoundRectRgn(0, 0, width + 1, height + 1, corner, corner);
  if (region != nullptr) {
    SetWindowRgn(hwnd, region, TRUE); // The system owns the region after this call.
  }

  ShowWindow(hwnd, SW_SHOWNORMAL);
  UpdateWindow(hwnd);
  SetForegroundWindow(hwnd);
  if (state.accept_button != nullptr) {
    SetFocus(state.accept_button);
  }

  MSG message;
  while (GetMessageW(&message, nullptr, 0, 0) > 0) {
    TranslateMessage(&message);
    DispatchMessageW(&message);
  }
  popup_slot.store(nullptr);
  popup_destroy_fonts(&state);
  return state.choice;
}

void send_popup_command(fragd_bridge *bridge, const std::string &command) {
  char *reply = fragd_bridge_command(bridge, command.c_str());
  if (reply != nullptr) {
    fragd_bridge_free_string(reply);
  }
}

class PopupMonitor {
public:
  PopupMonitor(fragd_bridge *bridge, void *owner)
      : bridge_(bridge), owner_(static_cast<HWND>(owner)) {}
  ~PopupMonitor() { stop(); }

  void start() {
    if (thread_.joinable()) {
      return;
    }
    stop_.store(false);
    thread_ = std::thread([this] { run(); });
  }

  void stop() {
    if (!thread_.joinable()) {
      return;
    }
    stop_.store(true);
    HWND popup = static_cast<HWND>(popup_hwnd_.load());
    if (popup != nullptr) {
      PostMessageW(popup, WM_CLOSE, 0, 0);
    }
    thread_.join();
  }

private:
  void run() {
    std::set<std::string> prompted;
    while (!stop_.load()) {
      char *raw = fragd_bridge_pending_requests(bridge_);
      std::vector<PendingRequestInfo> pending =
          raw != nullptr ? parse_pending_requests(std::string(raw)) : std::vector<PendingRequestInfo>();
      if (raw != nullptr) {
        fragd_bridge_free_string(raw);
      }

      // Forget ids that are no longer pending so a later request can prompt again.
      for (auto it = prompted.begin(); it != prompted.end();) {
        bool still_pending = false;
        for (const PendingRequestInfo &request : pending) {
          if (request.id == *it) {
            still_pending = true;
            break;
          }
        }
        if (still_pending) {
          ++it;
        } else {
          it = prompted.erase(it);
        }
      }

      for (const PendingRequestInfo &request : pending) {
        if (stop_.load()) {
          break;
        }
        if (prompted.count(request.id) != 0) {
          continue;
        }
        prompted.insert(request.id);
        int choice = show_incoming_popup(bridge_, owner_, request, popup_hwnd_);
        if (stop_.load()) {
          break;
        }
        if (choice == 1) {
          // Choosing where files go is part of accepting.
          FolderPick pick = choose_folder_native(nullptr);
          if (!pick.cancelled && pick.error.empty() && !pick.path.empty()) {
            send_popup_command(
                bridge_,
                "{\"cmd\":\"respond_request\",\"request_id\":" + json_quote(request.id) +
                    ",\"accept\":true,\"save_dir\":" + json_quote(pick.path) + "}");
          }
        } else if (choice == 2) {
          send_popup_command(bridge_,
                             "{\"cmd\":\"respond_request\",\"request_id\":" + json_quote(request.id) +
                                 ",\"accept\":false}");
        }
      }

      for (int i = 0; i < 10 && !stop_.load(); ++i) {
        std::this_thread::sleep_for(std::chrono::milliseconds(25));
      }
    }
  }

  fragd_bridge *bridge_ = nullptr;
  HWND owner_ = nullptr;
  std::atomic<bool> stop_{false};
  std::atomic<void *> popup_hwnd_{nullptr};
  std::thread thread_;
};

#else

class PopupMonitor {
public:
  PopupMonitor(fragd_bridge *, void *) {}
  void start() {}
  void stop() {}
};

#endif

// ---------------------------------------------------------------------------
// Application icon and external site
// ---------------------------------------------------------------------------

void apply_window_icon(void *owner) {
#ifdef _WIN32
  HWND hwnd = static_cast<HWND>(owner);
  if (hwnd == nullptr) {
    return;
  }
  HINSTANCE instance = GetModuleHandleW(nullptr);
  HICON big_icon = static_cast<HICON>(LoadImageW(
      instance, MAKEINTRESOURCEW(101), IMAGE_ICON, GetSystemMetrics(SM_CXICON),
      GetSystemMetrics(SM_CYICON), LR_DEFAULTCOLOR));
  HICON small_icon = static_cast<HICON>(LoadImageW(
      instance, MAKEINTRESOURCEW(101), IMAGE_ICON, GetSystemMetrics(SM_CXSMICON),
      GetSystemMetrics(SM_CYSMICON), LR_DEFAULTCOLOR));
  if (big_icon != nullptr) {
    SendMessageW(hwnd, WM_SETICON, ICON_BIG, reinterpret_cast<LPARAM>(big_icon));
  }
  if (small_icon != nullptr) {
    SendMessageW(hwnd, WM_SETICON, ICON_SMALL, reinterpret_cast<LPARAM>(small_icon));
  }
#else
  (void)owner;
#endif
}

bool open_external_url(const std::string &url) {
#ifdef _WIN32
  std::wstring target = utf8_to_wide(url);
  HINSTANCE result = ShellExecuteW(nullptr, L"open", target.c_str(), nullptr, nullptr, SW_SHOWNORMAL);
  return reinterpret_cast<INT_PTR>(result) > 32;
#elif defined(__APPLE__)
  std::string command = "open " + shell_quote(url) + " >/dev/null 2>&1";
  return std::system(command.c_str()) == 0;
#else
  std::string command = "xdg-open " + shell_quote(url) + " >/dev/null 2>&1";
  return std::system(command.c_str()) == 0;
#endif
}

// ---------------------------------------------------------------------------
// Application entry
// ---------------------------------------------------------------------------

const char *platform_name() {
#if defined(_WIN32)
  return "windows";
#elif defined(__APPLE__)
  return "macos";
#else
  return "linux";
#endif
}

int run_app(const std::vector<std::string> &raw_args) {
  AppOptions options = parse_args(raw_args);
  if (options.help) {
#ifdef _WIN32
    MessageBoxA(nullptr, kUsage, "FRAGD", MB_OK);
#else
    std::fputs(kUsage, stdout);
#endif
    return 0;
  }

  if (!options.local &&
      options.server.rfind("ws://", 0) != 0 && options.server.rfind("wss://", 0) != 0) {
    show_error_dialog("FRAGD",
                      "The relay URL must start with ws:// or wss://.\n\nCurrent value: " + options.server);
    return 2;
  }

  fs::path exe_dir = executable_dir();
  std::vector<fs::path> candidates;
  std::string env_web = env_utf8("FRAGD_WEB_DIR");
  if (!env_web.empty()) {
    candidates.emplace_back(path_from_utf8(env_web));
  }
  if (!exe_dir.empty()) {
    candidates.push_back(exe_dir / "web");
  }
  if (std::strlen(FRAGD_DEV_WEB_DIR) > 0) {
    candidates.emplace_back(path_from_utf8(FRAGD_DEV_WEB_DIR));
  }
  fs::path web_dir;
  for (const fs::path &candidate : candidates) {
    std::error_code ec;
    if (fs::is_regular_file(candidate / "index.html", ec) && !ec) {
      web_dir = candidate;
      break;
    }
  }
  if (web_dir.empty()) {
    show_error_dialog("FRAGD", "The interface files (web/index.html) could not be found.\n\n"
                              "Set FRAGD_WEB_DIR to the folder containing the FRAGD web interface.");
    return 1;
  }

  std::string config = "{";
  config += "\"data_dir\":" + json_quote(options.home);
  config += ",\"server_url\":" + json_quote(options.server);
  config += std::string(",\"local\":") + (options.local ? "true" : "false");
  if (!options.name.empty()) {
    config += ",\"device_name\":" + json_quote(options.name);
  }
  std::string announce = env_utf8("FRAGD_ANNOUNCE_ADDR");
  if (!announce.empty()) {
    config += ",\"announce_addr\":" + json_quote(announce);
  }
  if (env_flag("FRAGD_FORCE_RELAY")) {
    config += ",\"force_relay\":true";
  }
  config += "}";

  fragd_bridge *bridge = fragd_bridge_create(config.c_str());
  if (bridge == nullptr) {
    show_error_dialog("FRAGD", "FRAGD could not start.\n\nThe device identity in the data folder may be "
                              "unreadable or the folder is not writable.\n\nData folder: " + options.home);
    return 1;
  }

  int exit_code = 0;
  try {
    webview::webview window(options.debug, nullptr);
    window.set_title("FRAGD");
    window.set_size(1120, 740, WEBVIEW_HINT_NONE);

    void *owner = nullptr;
    auto native_window = window.window();
    if (native_window.ok()) {
      owner = native_window.value();
    }
    apply_window_icon(owner);
    PopupMonitor popup_monitor(bridge, owner);

    window.bind("__hostCommand", [bridge](const std::string &request) -> std::string {
      std::string command = first_binding_string(request);
      if (command.empty()) {
        return "{\"ok\":false,\"error\":\"missing command\"}";
      }
      char *reply = fragd_bridge_command(bridge, command.c_str());
      std::string result = reply != nullptr ? std::string(reply) : "{\"ok\":false,\"error\":\"no reply\"}";
      fragd_bridge_free_string(reply);
      return result;
    });

    window.bind("__hostPoll", [bridge](const std::string &) -> std::string {
      char *events = fragd_bridge_poll(bridge, 64);
      std::string result = events != nullptr ? std::string(events) : "[]";
      fragd_bridge_free_string(events);
      return result;
    });

    window.bind("__hostChooseFiles", [owner](const std::string &) -> std::string {
      std::string error;
      std::vector<std::string> paths = choose_files_native(owner, error);
      if (!error.empty()) {
        return "{\"error\":" + json_quote(error) + "}";
      }
      return file_entries_json(paths);
    });

    window.bind("__hostChooseFolder", [owner](const std::string &) -> std::string {
      FolderPick pick = choose_folder_native(owner);
      if (!pick.error.empty()) {
        return "{\"error\":" + json_quote(pick.error) + "}";
      }
      return "{\"path\":" + json_quote(pick.cancelled ? std::string() : pick.path) + "}";
    });

    window.bind("__hostOpenFolder", [](const std::string &request) -> std::string {
      std::string path = first_binding_string(request);
      if (path.empty()) {
        return "{\"ok\":false,\"error\":\"no folder selected\"}";
      }
      if (open_in_file_manager_native(path)) {
        return "{\"ok\":true}";
      }
      return "{\"ok\":false,\"error\":\"could not open the selected folder\"}";
    });

    window.bind("__hostAppInfo", [](const std::string &) -> std::string {
      return std::string("{\"version\":") + json_quote(FRAGD_VERSION) + ",\"platform\":" +
             json_quote(platform_name()) + "}";
    });

    window.bind("__hostOpenGitHub", [](const std::string &) -> std::string {
      // The URL is fixed in native code; the page cannot ask the host to open
      // arbitrary targets.
      if (open_external_url("https://github.com/JetArndt/fragd")) {
        return "{\"ok\":true}";
      }
      return "{\"ok\":false,\"error\":\"could not open the browser\"}";
    });

    window.navigate(file_url_from_path(web_dir / "index.html"));
    popup_monitor.start();
    window.run();
  } catch (const webview::exception &error) {
    show_error_dialog("FRAGD", std::string("The window could not be created: ") + error.what());
    exit_code = 1;
  } catch (const std::exception &error) {
    show_error_dialog("FRAGD", std::string("Unexpected error: ") + error.what());
    exit_code = 1;
  }

  fragd_bridge_destroy(bridge);
  return exit_code;
}

} // namespace

#ifdef _WIN32
int WINAPI WinMain(HINSTANCE, HINSTANCE, LPSTR, int) {
  int argc = 0;
  LPWSTR *wide_args = CommandLineToArgvW(GetCommandLineW(), &argc);
  std::vector<std::string> args;
  if (wide_args != nullptr) {
    for (int i = 0; i < argc; ++i) {
      args.push_back(wide_to_utf8(std::wstring(wide_args[i])));
    }
    LocalFree(wide_args);
  }
  return run_app(args);
}
#else
int main(int argc, char **argv) {
  std::vector<std::string> args;
  for (int i = 0; i < argc; ++i) {
    args.emplace_back(argv[i]);
  }
  return run_app(args);
}
#endif
