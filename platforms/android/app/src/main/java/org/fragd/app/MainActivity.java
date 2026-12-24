package org.fragd.app;

import android.app.Activity;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.provider.OpenableColumns;
import android.view.Window;
import android.webkit.JavascriptInterface;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Toast;

import org.json.JSONArray;
import org.json.JSONObject;

import java.io.File;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.TimeUnit;

/**
 * Android host for the shared FRAGD web interface.
 *
 * The Rust engine runs in LAN mode as a client-only device: it finds the FRAGD
 * relay hosted by a PC on the same Wi-Fi/LAN and joins it. A phone never hosts
 * its own relay, so a PC and phone on the same network always share one
 * signaling channel. This activity only supplies the WebView, a synchronous JS
 * bridge (backed by JNI), the system document picker, and an app-private
 * Downloads folder for received files.
 */
public class MainActivity extends Activity {
    private static final int REQ_PICK_FILES = 4101;

    private WebView webView;
    private long engineHandle = 0;
    private File downloadDir;
    private WifiManager.MulticastLock multicastLock;
    private final ArrayBlockingQueue<List<Uri>> pickerResults = new ArrayBlockingQueue<>(4);

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Window window = getWindow();
        window.setStatusBarColor(0xFF0C0C0C);
        window.setNavigationBarColor(0xFF0C0C0C);

        File external = getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS);
        downloadDir = new File(external != null ? external : getFilesDir(), "FRAGD");
        //noinspection ResultOfMethodCallIgnored
        downloadDir.mkdirs();
        acquireMulticastLock();

        File dataDir = new File(getFilesDir(), "fragd");
        try {
            JSONObject config = new JSONObject();
            config.put("data_dir", dataDir.getAbsolutePath());
            config.put("server_url", "");
            config.put("local", true);
            // Phones join the relay hosted by a PC on the LAN; they never
            // create a second relay of their own.
            config.put("local_allow_host", false);
            String model = Build.MODEL == null ? "" : Build.MODEL.trim();
            config.put("device_name", model.isEmpty() ? "Android device" : model);
            config.put("default_save_dir", downloadDir.getAbsolutePath());
            engineHandle = FragdNative.nativeCreate(config.toString());
        } catch (Exception error) {
            engineHandle = 0;
        }
        if (engineHandle == 0) {
            Toast.makeText(this, "Could not start FRAGD engine", Toast.LENGTH_LONG).show();
        }

        webView = new WebView(this);
        webView.setBackgroundColor(0xFF0C0C0C);
        WebSettings settings = webView.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setAllowFileAccess(true);
        settings.setAllowContentAccess(true);
        settings.setMediaPlaybackRequiresUserGesture(false);
        webView.addJavascriptInterface(new AndroidHost(), "__androidHost");
        webView.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                // The interface is fully local; external links go through the
                // native openGitHub/openFolder methods instead.
                return true;
            }
        });
        webView.loadUrl("file:///android_asset/web/index.html");
        setContentView(webView);
    }

    private void acquireMulticastLock() {
        try {
            WifiManager wifi = (WifiManager) getApplicationContext().getSystemService(WIFI_SERVICE);
            if (wifi != null) {
                multicastLock = wifi.createMulticastLock("fragd-lan");
                multicastLock.setReferenceCounted(false);
                multicastLock.acquire();
            }
        } catch (Exception ignored) {
            // Broadcast discovery still works on many devices without the lock.
        }
    }

    @Override
    protected void onDestroy() {
        if (engineHandle != 0) {
            FragdNative.nativeDestroy(engineHandle);
            engineHandle = 0;
        }
        if (multicastLock != null) {
            try {
                multicastLock.release();
            } catch (Exception ignored) {
            }
            multicastLock = null;
        }
        if (webView != null) {
            webView.destroy();
            webView = null;
        }
        super.onDestroy();
    }

    @Override
    @SuppressWarnings("deprecation")
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode != REQ_PICK_FILES) {
            return;
        }
        List<Uri> uris = new ArrayList<>();
        if (resultCode == RESULT_OK && data != null) {
            if (data.getClipData() != null) {
                for (int i = 0; i < data.getClipData().getItemCount(); i++) {
                    uris.add(data.getClipData().getItemAt(i).getUri());
                }
            } else if (data.getData() != null) {
                uris.add(data.getData());
            }
        }
        pickerResults.offer(uris);
    }

    /** Blocking method called from the WebView's JavaBridge thread. */
    @SuppressWarnings("deprecation")
    private String chooseFilesBlocking() {
        pickerResults.clear();
        runOnUiThread(() -> {
            try {
                Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT);
                intent.addCategory(Intent.CATEGORY_OPENABLE);
                intent.setType("*/*");
                intent.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
                startActivityForResult(intent, REQ_PICK_FILES);
            } catch (Exception error) {
                pickerResults.offer(new ArrayList<>());
            }
        });

        List<Uri> uris;
        try {
            uris = pickerResults.poll(10, TimeUnit.MINUTES);
        } catch (InterruptedException error) {
            return "{\"error\":\"File picker interrupted.\"}";
        }
        if (uris == null || uris.isEmpty()) {
            return "[]";
        }

        File pickedDir = new File(getCacheDir(), "picked");
        deleteRecursively(pickedDir);
        //noinspection ResultOfMethodCallIgnored
        pickedDir.mkdirs();

        JSONArray output = new JSONArray();
        int index = 0;
        for (Uri uri : uris) {
            try {
                String displayName = displayName(uri);
                if (displayName == null || displayName.trim().isEmpty()) {
                    displayName = "file-" + (index + 1);
                }
                String safeName = displayName.replace('/', '_').replace('\\', '_').replace("\u0000", "");
                if (safeName.trim().isEmpty() || safeName.equals(".") || safeName.equals("..")) {
                    safeName = "file-" + (index + 1);
                }
                File slot = new File(pickedDir, String.valueOf(index));
                //noinspection ResultOfMethodCallIgnored
                slot.mkdirs();
                File target = new File(slot, safeName);
                copyUri(uri, target);
                JSONObject file = new JSONObject();
                file.put("path", target.getAbsolutePath());
                file.put("name", displayName);
                file.put("size", target.length());
                output.put(file);
                index++;
            } catch (Exception error) {
                return "{\"error\":\"Could not read the selected file.\"}";
            }
        }
        return output.toString();
    }

    private String displayName(Uri uri) {
        try (Cursor cursor = getContentResolver().query(uri, null, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) {
                int column = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME);
                if (column >= 0) {
                    String value = cursor.getString(column);
                    if (value != null && !value.isEmpty()) {
                        return value;
                    }
                }
            }
        } catch (Exception ignored) {
        }
        String last = uri.getLastPathSegment();
        return last == null ? null : last.substring(last.lastIndexOf('/') + 1);
    }

    private void copyUri(Uri uri, File target) throws Exception {
        try (InputStream input = getContentResolver().openInputStream(uri);
             OutputStream output = new FileOutputStream(target)) {
            if (input == null) {
                throw new IllegalStateException("No input stream");
            }
            byte[] buffer = new byte[64 * 1024];
            int read;
            while ((read = input.read(buffer)) > 0) {
                output.write(buffer, 0, read);
            }
        }
    }

    private void deleteRecursively(File file) {
        if (file == null || !file.exists()) {
            return;
        }
        File[] children = file.listFiles();
        if (children != null) {
            for (File child : children) {
                deleteRecursively(child);
            }
        }
        //noinspection ResultOfMethodCallIgnored
        file.delete();
    }

    /** Methods exposed to JavaScript as window.__androidHost. */
    private final class AndroidHost {
        @JavascriptInterface
        public String command(String json) {
            if (engineHandle == 0) {
                return "{\"ok\":false,\"error\":\"engine is not running\"}";
            }
            return FragdNative.nativeCommand(engineHandle, json);
        }

        @JavascriptInterface
        public String poll() {
            if (engineHandle == 0) {
                return "[]";
            }
            return FragdNative.nativePoll(engineHandle);
        }

        @JavascriptInterface
        public String chooseFiles() {
            return chooseFilesBlocking();
        }

        @JavascriptInterface
        public String chooseFolder() {
            try {
                // Android scoped storage does not give raw paths from the SAF
                // folder picker; received files go to the app's own Downloads.
                return new JSONObject().put("path", downloadDir.getAbsolutePath()).toString();
            } catch (Exception error) {
                return "{\"error\":\"Could not prepare the download folder.\"}";
            }
        }

        @JavascriptInterface
        public String openFolder(String path) {
            runOnUiThread(() -> Toast.makeText(MainActivity.this, "Saved in " + path,
                    Toast.LENGTH_LONG).show());
            return "{\"ok\":true}";
        }

        @JavascriptInterface
        public String openGitHub() {
            runOnUiThread(() -> {
                try {
                    startActivity(new Intent(Intent.ACTION_VIEW,
                            Uri.parse("https://github.com/JetArndt/fragd")));
                } catch (Exception error) {
                    Toast.makeText(MainActivity.this, "Could not open GitHub", Toast.LENGTH_SHORT).show();
                }
            });
            return "{\"ok\":true}";
        }

        @JavascriptInterface
        public String appInfo() {
            return "{\"version\":\"0.1.0\",\"platform\":\"android\"}";
        }

        @JavascriptInterface
        public String pendingRequests() {
            if (engineHandle == 0) {
                return "";
            }
            return FragdNative.nativePendingRequests(engineHandle);
        }
    }
}
