package ai.blackfox.hub;

import android.app.Activity;
import android.app.AlertDialog;
import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.content.SharedPreferences;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.net.http.SslError;
import android.os.Build;
import android.os.Bundle;
import android.text.InputType;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.view.WindowInsets;
import android.view.inputmethod.InputMethodManager;
import android.webkit.CookieManager;
import android.webkit.JsPromptResult;
import android.webkit.JsResult;
import android.webkit.PermissionRequest;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.SslErrorHandler;
import android.webkit.URLUtil;
import android.webkit.ValueCallback;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceError;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.EditText;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.PopupMenu;
import android.widget.ProgressBar;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;
import org.json.JSONObject;
import org.json.JSONTokener;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.util.ArrayList;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/** Native Android host for the single BlackFox web UI. No JS-to-native bridge. */
public class MainActivity extends Activity {
    private static final int BG = Color.rgb(16,19,28), PANEL = Color.rgb(26,31,44);
    private static final int TEXT = Color.rgb(242,243,248), MUTED = Color.rgb(169,179,199), ACCENT = Color.rgb(255,173,102);
    private static final int PICK_FILES = 101, SAVE_FILE = 102;
    private static final long MAX_DOWNLOAD = 64L * 1024 * 1024;
    private final ExecutorService io = Executors.newSingleThreadExecutor();
    private SharedPreferences prefs;
    private LinearLayout root, toolbar;
    private FrameLayout content;
    private View setup;
    private LinearLayout errorPanel;
    private EditText addressInput;
    private TextView subtitle, errorText;
    private ProgressBar progress;
    WebView web;
    String hub = "";
    private boolean failed, showingSetup;
    private long navigationEpoch;
    private ValueCallback<Uri[]> fileChooser;
    private Download pendingDownload;

    @Override public void onCreate(Bundle state) {
        super.onCreate(state);
        prefs = getSharedPreferences("connection", MODE_PRIVATE);
        root = new LinearLayout(this); root.setOrientation(LinearLayout.VERTICAL); root.setBackgroundColor(BG);
        setContentView(root);
        if (Build.VERSION.SDK_INT >= 30) {
            getWindow().setDecorFitsSystemWindows(false);
            root.setOnApplyWindowInsetsListener((v, insets) -> {
                android.graphics.Insets bars = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
                int bottom = Math.max(bars.bottom, insets.getInsets(WindowInsets.Type.ime()).bottom);
                v.setPadding(bars.left, bars.top, bars.right, bottom);
                return WindowInsets.CONSUMED;
            });
        } else root.setFitsSystemWindows(true);
        buildToolbar();
        progress = new ProgressBar(this, null, android.R.attr.progressBarStyleHorizontal);
        progress.setProgressTintList(android.content.res.ColorStateList.valueOf(ACCENT));
        root.addView(progress, new LinearLayout.LayoutParams(-1, dp(2)));
        content = new FrameLayout(this); root.addView(content, new LinearLayout.LayoutParams(-1, 0, 1));
        buildWebView(); buildError(); buildSetup();
        String saved = prefs.getString("hub", "");
        String proposed = incomingAddress(getIntent());
        if (!proposed.isEmpty()) { showSetup(); addressInput.setText(proposed); }
        else if (state != null && state.getBoolean("setupVisible")) {
            hub = saved; showSetup(); addressInput.setText(state.getString("pendingAddress", saved));
        } else if (!saved.isEmpty()) {
            try {
                hub = HubAddress.normalize(saved, BuildConfig.DEBUG);
                showingSetup = false; setup.setVisibility(View.GONE); toolbar.setVisibility(View.VISIBLE);
                if (state == null || web.restoreState(state) == null) openHub(hub);
                else subtitle.setText(Uri.parse(hub).getAuthority());
            } catch (IllegalArgumentException e) { showSetup(); }
        } else showSetup();
        if (Build.VERSION.SDK_INT >= 33)
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(0, this::handleBack);
    }

    private int dp(float n) { return Math.round(n * getResources().getDisplayMetrics().density); }
    private GradientDrawable surface(int color, int radius) {
        GradientDrawable d = new GradientDrawable(); d.setColor(color); d.setCornerRadius(dp(radius)); return d;
    }
    private TextView label(String value, int size, int color) {
        TextView t = new TextView(this); t.setText(value); t.setTextSize(size); t.setTextColor(color); return t;
    }
    private Button button(String value, boolean primary) {
        Button b = new Button(this); b.setText(value); b.setAllCaps(false); b.setTextSize(16);
        b.setMinHeight(dp(52)); b.setPadding(dp(16), dp(8), dp(16), dp(8));
        b.setTextColor(primary ? BG : TEXT); b.setBackground(surface(primary ? ACCENT : PANEL, 14)); return b;
    }
    private void gap(LinearLayout target, int size) { target.addView(new View(this), new LinearLayout.LayoutParams(1, dp(size))); }
    private void buildToolbar() {
        toolbar = new LinearLayout(this); toolbar.setGravity(Gravity.CENTER_VERTICAL); toolbar.setPadding(dp(8), 0, dp(8), 0);
        Button back = button("‹", false); back.setTextSize(26); back.setContentDescription("Назад");
        toolbar.addView(back, new LinearLayout.LayoutParams(dp(48), dp(48))); back.setOnClickListener(v -> handleBack());
        LinearLayout name = new LinearLayout(this); name.setOrientation(LinearLayout.VERTICAL); name.setPadding(dp(10),0,0,0);
        TextView title = label("BlackFox Hub", 16, TEXT); title.setTypeface(Typeface.DEFAULT, Typeface.BOLD); name.addView(title);
        subtitle = label("Подключение", 11, MUTED); subtitle.setSingleLine(true); subtitle.setEllipsize(android.text.TextUtils.TruncateAt.MIDDLE); name.addView(subtitle);
        toolbar.addView(name, new LinearLayout.LayoutParams(0,-2,1));
        Button menu = button("⋮", false); menu.setTextSize(24); menu.setId(R.id.hub_menu); menu.setContentDescription("Меню приложения");
        toolbar.addView(menu, new LinearLayout.LayoutParams(dp(48), dp(48))); menu.setOnClickListener(this::showMenu);
        root.addView(toolbar, new LinearLayout.LayoutParams(-1,dp(56)));
    }
    private void buildSetup() {
        ScrollView scroll = new ScrollView(this); scroll.setFillViewport(true); scroll.setBackgroundColor(BG); scroll.setId(R.id.hub_setup);
        LinearLayout page = new LinearLayout(this); page.setOrientation(LinearLayout.VERTICAL); page.setGravity(Gravity.CENTER_VERTICAL);
        page.setPadding(dp(26), dp(28), dp(26), dp(28)); scroll.addView(page, new ScrollView.LayoutParams(-1,-1));
        ImageView mark = new ImageView(this); mark.setImageResource(R.drawable.ic_fox); mark.setContentDescription("BlackFox");
        page.addView(mark, new LinearLayout.LayoutParams(dp(72),dp(72))); gap(page,16);
        TextView kicker = label("BLACKFOX  /  МОБИЛЬНЫЙ ХАБ", 11, ACCENT); kicker.setLetterSpacing(.12f); page.addView(kicker); gap(page,12);
        TextView title = label("BlackFox\nна телефоне", 34, TEXT); title.setTypeface(Typeface.DEFAULT, Typeface.BOLD); page.addView(title); gap(page,12);
        TextView intro = label("Чаты, модели и среда разработки — в одном приложении.", 16, MUTED); intro.setLineSpacing(dp(3),1); page.addView(intro); gap(page,30);
        LinearLayout card = new LinearLayout(this); card.setOrientation(LinearLayout.VERTICAL); card.setPadding(dp(18),dp(18),dp(18),dp(18)); card.setBackground(surface(PANEL,20));
        card.addView(label("Адрес вашего хаба",14,TEXT)); gap(card,8);
        addressInput = new EditText(this); addressInput.setId(R.id.hub_address); addressInput.setTextColor(TEXT); addressInput.setHintTextColor(MUTED);
        addressInput.setHint("https://hub.example.ts.net:8765"); addressInput.setTextSize(14); addressInput.setSingleLine(true);
        addressInput.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI); addressInput.setSelectAllOnFocus(true);
        addressInput.setImeOptions(android.view.inputmethod.EditorInfo.IME_ACTION_GO); addressInput.setMinHeight(dp(52)); card.addView(addressInput, new LinearLayout.LayoutParams(-1,-2)); gap(card,14);
        Button connect = button("Подключиться  →",true); connect.setId(R.id.hub_connect); card.addView(connect,new LinearLayout.LayoutParams(-1,dp(54)));
        connect.setOnClickListener(v -> connectInput()); addressInput.setOnEditorActionListener((v,action,event) -> { if(action==android.view.inputmethod.EditorInfo.IME_ACTION_GO){connectInput();return true;}return false; });
        gap(card,14); TextView hint = label("Для адреса в сети Tailscale включите Tailscale на телефоне. Компьютер с хабом должен быть доступен.",12,MUTED); hint.setLineSpacing(dp(2),1); card.addView(hint);
        page.addView(card,new LinearLayout.LayoutParams(-1,-2)); gap(page,22);
        page.addView(label("Адрес запоминается на устройстве. Пароль вводится на странице хаба.",12,MUTED)); gap(page,12);
        page.addView(label("Версия " + BuildConfig.VERSION_NAME + "  ·  Android " + Build.VERSION.RELEASE,11,MUTED));
        setup = scroll; content.addView(setup,new FrameLayout.LayoutParams(-1,-1));
    }
    void showSetup() {
        showingSetup = true; navigationEpoch++; web.stopLoading(); setup.setVisibility(View.VISIBLE); toolbar.setVisibility(View.GONE); progress.setVisibility(View.GONE);
        errorPanel.setVisibility(View.GONE); addressInput.setText(hub.isEmpty() ? prefs.getString("hub", "") : hub);
        addressInput.clearFocus(); setup.requestFocus();
    }
    private void connectInput() {
        try {
            String next = HubAddress.normalize(addressInput.getText().toString(), BuildConfig.DEBUG);
            addressInput.setError(null);
            ((InputMethodManager)getSystemService(INPUT_METHOD_SERVICE)).hideSoftInputFromWindow(addressInput.getWindowToken(),0);
            prefs.edit().putString("hub",next).apply(); openHub(next);
        } catch (IllegalArgumentException e) { addressInput.setError(e.getMessage()); }
    }
    void openHub(String value) {
        boolean changed = !hub.isEmpty() && !hub.equals(value); hub = value; showingSetup = false;
        // Tear down the old document and its in-flight callbacks when changing servers.
        // Cookies and storage remain isolated by browser origin, but no old page stays active.
        if(changed)replaceWebView();
        setup.setVisibility(View.GONE); toolbar.setVisibility(View.VISIBLE); errorPanel.setVisibility(View.GONE);
        failed=false; subtitle.setText(Uri.parse(hub).getAuthority());
        armNavigationTimeout(web);
        web.loadUrl(hub);
    }
    private void armNavigationTimeout(WebView view){
        long attempt=++navigationEpoch;
        view.postDelayed(()->{
            if(view==web && attempt==navigationEpoch && !showingSetup && !isFinishing()){
                view.stopLoading();showError("Хаб не ответил за 15 секунд. Проверьте подключение Tailscale, адрес хаба и доступность компьютера, затем повторите попытку.");
            }
        },15000);
    }
    private void replaceWebView(){
        if(fileChooser!=null){fileChooser.onReceiveValue(null);fileChooser=null;}
        pendingDownload=null;web.stopLoading();content.removeView(web);web.destroy();
        buildWebView();content.removeView(web);content.addView(web,0,new FrameLayout.LayoutParams(-1,-1));
    }
    private void buildError() {
        errorPanel = new LinearLayout(this); errorPanel.setOrientation(LinearLayout.VERTICAL); errorPanel.setGravity(Gravity.CENTER);
        errorPanel.setPadding(dp(30),dp(28),dp(30),dp(28)); errorPanel.setBackgroundColor(BG); errorPanel.setId(R.id.hub_error);
        TextView title=label("Не удалось открыть хаб",24,TEXT); title.setTypeface(Typeface.DEFAULT,Typeface.BOLD); errorPanel.addView(title); gap(errorPanel,18);
        errorText=label("",15,MUTED); errorText.setLineSpacing(dp(4),1); errorPanel.addView(errorText); gap(errorPanel,26);
        Button retry=button("Повторить подключение",true); retry.setOnClickListener(v->openHub(hub)); errorPanel.addView(retry,new LinearLayout.LayoutParams(-1,dp(54)));gap(errorPanel,12);
        Button change=button("Изменить адрес",false); change.setOnClickListener(v->showSetup());errorPanel.addView(change,new LinearLayout.LayoutParams(-1,dp(54)));
        errorPanel.setVisibility(View.GONE);content.addView(errorPanel,new FrameLayout.LayoutParams(-1,-1));
    }
    private void showError(String message) {
        navigationEpoch++;failed=true; progress.setVisibility(View.GONE); errorText.setText(message); subtitle.setText("Нет соединения");
        if(!showingSetup)errorPanel.setVisibility(View.VISIBLE);
    }

    @SuppressWarnings("SetJavaScriptEnabled")
    private void buildWebView() {
        web=new WebView(this); web.setId(R.id.hub_webview); web.setBackgroundColor(BG);
        WebSettings s=web.getSettings(); s.setJavaScriptEnabled(true);s.setDomStorageEnabled(true);
        s.setAllowFileAccess(false);s.setAllowContentAccess(false);s.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
        s.setJavaScriptCanOpenWindowsAutomatically(false);s.setMediaPlaybackRequiresUserGesture(true);
        s.setSafeBrowsingEnabled(true);s.setUseWideViewPort(true);s.setLoadWithOverviewMode(true);
        s.setSupportZoom(true);s.setBuiltInZoomControls(true);s.setDisplayZoomControls(false);
        s.setUserAgentString(s.getUserAgentString()+" BlackFoxHubAndroid/"+BuildConfig.VERSION_NAME);
        CookieManager.getInstance().setAcceptCookie(true);CookieManager.getInstance().setAcceptThirdPartyCookies(web,false);
        WebView.setWebContentsDebuggingEnabled(BuildConfig.DEBUG);
        web.setWebViewClient(new WebViewClient(){
            @Override public boolean shouldOverrideUrlLoading(WebView view,WebResourceRequest req){
                if(view!=web)return true;
                String url=req.getUrl().toString();
                if(HubAddress.sameOrigin(hub,url))return false;
                if(req.isForMainFrame() && req.hasGesture() && HubAddress.externalHttps(url))openExternal(url);
                return true;
            }
            @Override public void onPageStarted(WebView view,String url,android.graphics.Bitmap icon){
                // A callback from the preceding origin can arrive after the user switches hubs.
                // Navigation policy is enforced before loading; do not cancel a newer request here.
                if(view!=web || !HubAddress.sameOrigin(hub,url))return;
                failed=false;errorPanel.setVisibility(View.GONE);progress.setVisibility(showingSetup?View.GONE:View.VISIBLE);
                armNavigationTimeout(view);
                subtitle.setText(Uri.parse(hub).getAuthority());
            }
            @Override public void onPageFinished(WebView view,String url){
                if(view!=web || !HubAddress.sameOrigin(hub,url))return;
                navigationEpoch++;progress.setVisibility(View.GONE);CookieManager.getInstance().flush();
                if(!failed && !showingSetup)subtitle.setText(Uri.parse(hub).getAuthority());
            }
            @Override public void onReceivedError(WebView view,WebResourceRequest req,WebResourceError error){
                if(view==web && req.isForMainFrame() && HubAddress.sameOrigin(hub,req.getUrl().toString()))showError("Проверьте адрес, соединение Tailscale и работу компьютера с хабом. Затем повторите подключение.");
            }
            @Override public void onReceivedHttpError(WebView view,WebResourceRequest req,WebResourceResponse response){
                if(view==web && req.isForMainFrame() && HubAddress.sameOrigin(hub,req.getUrl().toString()))showError("Сервер ответил кодом "+response.getStatusCode()+". Проверьте доступ к хабу и повторите подключение.");
            }
            @Override public void onReceivedSslError(WebView view,SslErrorHandler handler,SslError error){
                handler.cancel();if(view==web && HubAddress.sameOrigin(hub,error.getUrl()))showError("Не удалось подтвердить сертификат HTTPS. Откройте хаб по имени, указанному в его сертификате, и проверьте дату на телефоне.");
            }
            @Override public boolean onRenderProcessGone(WebView view,RenderProcessGoneDetail detail){
                if(view!=web)return true;
                replaceWebView();
                showError("Android освободил память страницы. Нажмите «Повторить подключение», чтобы открыть хаб снова.");return true;
            }
        });
        web.setWebChromeClient(new WebChromeClient(){
            @Override public void onProgressChanged(WebView view,int value){if(view==web)progress.setProgress(value);}
            @Override public void onPermissionRequest(PermissionRequest request){request.deny();}
            @Override public boolean onShowFileChooser(WebView view,ValueCallback<Uri[]> callback,FileChooserParams params){
                if(!HubAddress.sameOrigin(hub,view.getUrl()))return false;
                if(fileChooser!=null)fileChooser.onReceiveValue(null);fileChooser=callback;
                Intent i=new Intent(Intent.ACTION_OPEN_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*");
                ArrayList<String> types=new ArrayList<>();for(String type:params.getAcceptTypes())if(type!=null && type.contains("/") && !type.contains(","))types.add(type);
                if(!types.isEmpty())i.putExtra(Intent.EXTRA_MIME_TYPES,types.toArray(new String[0]));
                i.putExtra(Intent.EXTRA_ALLOW_MULTIPLE,params.getMode()==FileChooserParams.MODE_OPEN_MULTIPLE);
                try{startActivityForResult(i,PICK_FILES);}catch(ActivityNotFoundException e){fileChooser.onReceiveValue(null);fileChooser=null;toast("На устройстве нет приложения выбора файлов.");}return true;
            }
            @Override public boolean onJsAlert(WebView v,String url,String message,JsResult result){
                new AlertDialog.Builder(MainActivity.this).setTitle("BlackFox Hub").setMessage(message).setPositiveButton("ОК",(d,w)->result.confirm()).setOnCancelListener(d->result.cancel()).show();return true;
            }
            @Override public boolean onJsConfirm(WebView v,String url,String message,JsResult result){
                new AlertDialog.Builder(MainActivity.this).setTitle("BlackFox Hub").setMessage(message).setPositiveButton("Продолжить",(d,w)->result.confirm()).setNegativeButton("Отмена",(d,w)->result.cancel()).setOnCancelListener(d->result.cancel()).show();return true;
            }
            @Override public boolean onJsPrompt(WebView v,String url,String message,String initial,JsPromptResult result){
                EditText input=new EditText(MainActivity.this);input.setText(initial);input.setSingleLine(false);
                new AlertDialog.Builder(MainActivity.this).setTitle("BlackFox Hub").setMessage(message).setView(input).setPositiveButton("ОК",(d,w)->result.confirm(input.getText().toString())).setNegativeButton("Отмена",(d,w)->result.cancel()).setOnCancelListener(d->result.cancel()).show();return true;
            }
        });
        web.setDownloadListener((url,agent,disposition,mime,length)->prepareDownload(url,disposition,mime));
        content.addView(web,new FrameLayout.LayoutParams(-1,-1));
    }

    private void showMenu(View anchor){
        PopupMenu menu=new PopupMenu(this,anchor);String[] labels={"Обновить страницу","Чат","Узлы","Терминал","Справка","Подключение к хабу","Открыть в браузере","Выйти на этом телефоне"};
        for(int i=0;i<labels.length;i++)menu.getMenu().add(0,i,i,labels[i]);
        menu.setOnMenuItemClickListener(item->{
            switch(item.getItemId()){
                case 0: failed=false;errorPanel.setVisibility(View.GONE);web.reload();break;
                case 1: navigate("chat");break;case 2:navigate("telemetry");break;case 3:navigate("terminal");break;case 4:navigate("help");break;
                case 5:showSetup();break;
                case 6:openExternal(HubAddress.sameOrigin(hub,web.getUrl())?web.getUrl():hub);break;
                case 7: new AlertDialog.Builder(this).setTitle("Выйти на этом телефоне?").setMessage("Локальные сессии и данные страниц будут удалены. Чаты и память на хабе сохранятся.").setNegativeButton("Отмена",null).setPositiveButton("Выйти",(d,w)->logout()).show();break;
            }return true;
        });menu.show();
    }
    private void navigate(String hash){errorPanel.setVisibility(View.GONE);web.loadUrl(hub+"#"+hash);}
    private void logout(){
        web.stopLoading();web.clearCache(true);
        android.webkit.WebStorage.getInstance().deleteAllData();
        replaceWebView();
        CookieManager.getInstance().removeAllCookies(v->CookieManager.getInstance().flush());showSetup();
    }
    private void openExternal(String url){
        if(!HubAddress.externalHttps(url)){toast("Этот адрес нельзя открыть вне приложения.");return;}
        try{startActivity(new Intent(Intent.ACTION_VIEW,Uri.parse(url)).addCategory(Intent.CATEGORY_BROWSABLE));}catch(ActivityNotFoundException e){toast("Браузер не найден.");}
    }
    private String incomingAddress(Intent intent){
        Uri uri=intent.getData();
        if(uri!=null && "blackfox".equals(uri.getScheme()) && "connect".equals(uri.getHost())){
            String proposed=uri.getQueryParameter("url");return proposed==null?"":proposed;
        }return "";
    }
    @Override protected void onNewIntent(Intent intent){super.onNewIntent(intent);setIntent(intent);String proposed=incomingAddress(intent);if(!proposed.isEmpty()){showSetup();addressInput.setText(proposed);}}
    // API 33+ uses the native OnBackInvokedDispatcher registered in onCreate.
    // This override is the compatibility path for API 26–32 only.
    @android.annotation.SuppressLint("GestureBackNavigation")
    @Override public void onBackPressed(){if(Build.VERSION.SDK_INT<33)handleBack();else super.onBackPressed();}
    void handleBack(){
        if(showingSetup){if(!hub.isEmpty()){setup.setVisibility(View.GONE);toolbar.setVisibility(View.VISIBLE);showingSetup=false;if(failed)errorPanel.setVisibility(View.VISIBLE);}else moveTaskToBack(true);}
        else if(web.canGoBack() && HubAddress.sameOrigin(hub,web.copyBackForwardList().getItemAtIndex(web.copyBackForwardList().getCurrentIndex()-1).getUrl())){errorPanel.setVisibility(View.GONE);web.goBack();}
        else moveTaskToBack(true);
    }
    @Override protected void onSaveInstanceState(Bundle state){web.saveState(state);state.putBoolean("setupVisible",showingSetup);state.putString("pendingAddress",addressInput.getText().toString());super.onSaveInstanceState(state);}
    @Override protected void onPause(){web.onPause();CookieManager.getInstance().flush();super.onPause();}
    @Override protected void onResume(){super.onResume();if(web!=null)web.onResume();}
    @Override protected void onDestroy(){if(fileChooser!=null)fileChooser.onReceiveValue(null);pendingDownload=null;web.destroy();io.shutdownNow();super.onDestroy();}
    private void toast(String message){Toast.makeText(this,message,Toast.LENGTH_LONG).show();}

    private static final class Download{
        String url,mime,name,cookie;byte[] bytes;
    }
    private void prepareDownload(String url,String disposition,String mime){
        if(pendingDownload!=null){toast("Завершите сохранение предыдущего файла.");return;}
        Download d=new Download();d.url=url;d.mime=(mime!=null && mime.matches("[a-zA-Z0-9.+-]+/[a-zA-Z0-9.+-]+"))?mime:"application/octet-stream";
        d.name=HubAddress.safeFileName(URLUtil.guessFileName(url,disposition,d.mime));
        if(url.startsWith("blob:") && HubAddress.sameOrigin(hub,url.substring(5)) && HubAddress.sameOrigin(hub,web.getUrl())){
            pendingDownload=d;
            String script="(async()=>{try{const b=await(await fetch("+JSONObject.quote(url)+")).blob();if(b.size>8388608)return '';return await new Promise(r=>{const f=new FileReader();f.onload=()=>r(f.result);f.onerror=()=>r('');f.readAsDataURL(b)});}catch(e){return '';}})()";
            // evaluateJavascript does not await Promises. Store only in page scope; poll a bounded result.
            String key="__blackfoxExport"+System.nanoTime();
            web.evaluateJavascript("window["+JSONObject.quote(key)+"]=null;"+script+".then(v=>window["+JSONObject.quote(key)+"]=v);",null);
            pollBlob(d,key,0);return;
        }
        if(!HubAddress.sameOrigin(hub,url)){toast("Сохранять можно только файлы выбранного хаба.");return;}
        d.cookie=CookieManager.getInstance().getCookie(url);pendingDownload=d;chooseSave(d);
    }
    private void pollBlob(Download d,String key,int attempt){
        if(pendingDownload!=d || isFinishing())return;
        web.evaluateJavascript("window["+JSONObject.quote(key)+"]",value->{
            if("null".equals(value) && attempt<50){web.postDelayed(()->pollBlob(d,key,attempt+1),100);return;}
            web.evaluateJavascript("delete window["+JSONObject.quote(key)+"]",null);
            try{
                Object decoded=new JSONTokener(value).nextValue();String data=decoded instanceof String?(String)decoded:"";
                int comma=data.indexOf(',');if(!data.startsWith("data:") || comma<0 || comma>200 || !data.substring(0,comma).endsWith(";base64"))throw new IllegalArgumentException();
                d.bytes=android.util.Base64.decode(data.substring(comma+1),android.util.Base64.DEFAULT);
                if(d.bytes.length>8388608)throw new IllegalArgumentException();chooseSave(d);
            }catch(Exception e){pendingDownload=null;toast("Экспорт не получен. Для файлов больше 8 МБ используйте браузер.");}
        });
    }
    private void chooseSave(Download d){
        Intent intent=new Intent(Intent.ACTION_CREATE_DOCUMENT).addCategory(Intent.CATEGORY_OPENABLE).setType(d.mime).putExtra(Intent.EXTRA_TITLE,d.name);
        try{startActivityForResult(intent,SAVE_FILE);}catch(ActivityNotFoundException e){pendingDownload=null;toast("Приложение сохранения файлов не найдено.");}
    }
    @Override protected void onActivityResult(int request,int result,Intent data){
        super.onActivityResult(request,result,data);
        if(request==PICK_FILES && fileChooser!=null){
            ArrayList<Uri> uris=new ArrayList<>();
            if(result==RESULT_OK && data!=null){
                if(data.getClipData()!=null){for(int i=0;i<Math.min(data.getClipData().getItemCount(),20);i++){Uri u=data.getClipData().getItemAt(i).getUri();if(u!=null && "content".equals(u.getScheme()))uris.add(u);}}
                else if(data.getData()!=null && "content".equals(data.getData().getScheme()))uris.add(data.getData());
            }fileChooser.onReceiveValue(uris.isEmpty()?null:uris.toArray(new Uri[0]));fileChooser=null;
        }
        if(request==SAVE_FILE){
            Download d=pendingDownload;pendingDownload=null;
            if(result==RESULT_OK && data!=null && data.getData()!=null && "content".equals(data.getData().getScheme()) && d!=null){
                Uri destination=data.getData();String origin=hub;
                io.execute(()->{
                    try(OutputStream out=getContentResolver().openOutputStream(destination,"wt")){
                        if(out==null)throw new java.io.IOException();
                        if(d.bytes!=null)out.write(d.bytes);else downloadTo(d,origin,out);
                        runOnUiThread(()->toast("Файл сохранён."));
                    }catch(Exception e){
                        try{android.provider.DocumentsContract.deleteDocument(getContentResolver(),destination);}catch(Exception ignored){}
                        runOnUiThread(()->toast("Не удалось сохранить файл. Проверьте соединение и повторите экспорт."));
                    }
                });
            }
        }
    }
    private void downloadTo(Download d,String origin,OutputStream out)throws Exception{
        String target=d.url;
        for(int redirect=0;redirect<5;redirect++){
            if(!HubAddress.sameOrigin(origin,target))throw new java.io.IOException("Origin changed");
            HttpURLConnection conn=(HttpURLConnection)new URL(target).openConnection();
            conn.setConnectTimeout(15000);conn.setReadTimeout(30000);conn.setInstanceFollowRedirects(false);
            if(d.cookie!=null)conn.setRequestProperty("Cookie",d.cookie);
            try{
                int status=conn.getResponseCode();
                if(status>=300 && status<400){String location=conn.getHeaderField("Location");if(location==null)throw new java.io.IOException();target=new URL(new URL(target),location).toString();continue;}
                if(status!=200 || conn.getContentLengthLong()>MAX_DOWNLOAD)throw new java.io.IOException();
                try(InputStream in=conn.getInputStream()){byte[] buffer=new byte[32768];long total=0;int n;while((n=in.read(buffer))!=-1){total+=n;if(total>MAX_DOWNLOAD || Thread.currentThread().isInterrupted())throw new java.io.IOException();out.write(buffer,0,n);}}return;
            }finally{conn.disconnect();}
        }throw new java.io.IOException("Redirect limit");
    }
}
