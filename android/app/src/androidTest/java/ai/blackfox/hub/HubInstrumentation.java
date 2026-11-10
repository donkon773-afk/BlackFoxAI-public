package ai.blackfox.hub;

import android.app.Activity;
import android.app.Instrumentation;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.os.Bundle;
import android.view.View;
import android.widget.EditText;
import org.json.JSONTokener;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicReference;

/** Device acceptance against the isolated hub. Never uses production credentials. */
public class HubInstrumentation extends Instrumentation {
    private MainActivity activity;
    private int current, failures;
    private Bundle args;
    @Override public void onCreate(Bundle arguments){args=arguments==null?new Bundle():arguments;super.onCreate(arguments);start();}
    interface Check {void run()throws Exception;}
    private void check(String name,Check test){
        Bundle b=new Bundle();b.putString("class",getClass().getName());b.putString("test",name);b.putInt("numtests",args.getString("smokeOnly","").equals("true")?2:7);b.putInt("current",++current);sendStatus(1,b);
        try{test.run();sendStatus(0,b);}catch(Throwable e){failures++;try{capture("failure-"+name+".png");}catch(Exception ignored){}b.putString("stack",e.toString());sendStatus(-2,b);}
    }
    private void require(boolean value,String detail){if(!value)throw new AssertionError(detail);}
    private Object js(String script)throws Exception{
        AtomicReference<String> result=new AtomicReference<>();CountDownLatch done=new CountDownLatch(1);
        runOnMainSync(()->activity.web.evaluateJavascript(script,v->{result.set(v);done.countDown();}));
        if(!done.await(5,TimeUnit.SECONDS))throw new AssertionError("WebView callback timed out");return new JSONTokener(result.get()).nextValue();
    }
    private void waitJs(String predicate)throws Exception{
        long deadline=System.currentTimeMillis()+20000;
        while(System.currentTimeMillis()<deadline){if(Boolean.TRUE.equals(js("Boolean("+predicate+")")))return;Thread.sleep(150);}
        throw new AssertionError("Page condition timed out: "+predicate+"; title="+js("document.title")+"; origin="+js("location.origin"));
    }
    private void connect(String url){runOnMainSync(()->{activity.showSetup();((EditText)activity.findViewById(R.id.hub_address)).setText(url);activity.findViewById(R.id.hub_connect).performClick();});}
    @Override public void onStart(){
        if(args.getString("smokeOnly","").equals("true")){releaseSmoke();return;}
        String qa=args.getString("hub","http://127.0.0.1:59035/");
        if(!qa.startsWith("http://127.0.0.1:")){Bundle b=new Bundle();b.putString("stream","Only isolated USB loopback QA is accepted");finish(Activity.RESULT_CANCELED,b);return;}
        getTargetContext().getSharedPreferences("connection",0).edit().clear().commit();
        Intent launch=new Intent(getTargetContext(),MainActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK|Intent.FLAG_ACTIVITY_CLEAR_TASK);
        activity=(MainActivity)startActivitySync(launch);
        check("nativeSetupValidation",()->{
            runOnMainSync(()->{((EditText)activity.findViewById(R.id.hub_address)).setText("http://example.org");activity.findViewById(R.id.hub_connect).performClick();});
            runOnMainSync(()->require(((EditText)activity.findViewById(R.id.hub_address)).getError()!=null,"HTTP validation missing"));
        });
        check("connectAndLoginIsolatedHub",()->{
            connect(qa);waitJs("document.title.includes('BlackFox') && (!!document.querySelector('#auPass') || (typeof State!=='undefined' && State.you && State.you.role==='dev_admin'))");
            if(Boolean.TRUE.equals(js("!!document.querySelector('#auPass')")))
                js("document.querySelector('#auPass').value='BlackFox-Dev-QA-2026';document.querySelector('#authBtn').click();true");
            waitJs("!document.querySelector('#authOverlay') && typeof State!=='undefined' && State.you && State.you.role==='dev_admin'");
            require(getTargetContext().getSharedPreferences("connection",0).getString("hub","").equals(qa),"Address was not persisted");
        });
        check("developmentAndResponsiveLayout",()->{
            runOnMainSync(()->activity.web.loadUrl(qa+"#terminal"));
            waitJs("!!document.querySelector('[data-tab=terminal].active')");
            js("document.querySelector('#tpTabs [data-sub=dev]').click();true");
            waitJs("document.body.innerText.includes('Схема команды') && document.body.innerText.includes('Контекст среды')");
            require(Boolean.TRUE.equals(js("document.documentElement.scrollWidth<=window.innerWidth+2")),"Page overflows phone viewport");
            capture("development-phone.png");
        });
        check("rotationKeepsPageAndSession",()->{
            runOnMainSync(()->activity.setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE));Thread.sleep(800);
            waitJs("typeof State!=='undefined' && State.you && State.you.role==='dev_admin'");
            require(Boolean.TRUE.equals(js("window.innerWidth>window.innerHeight")),"Landscape viewport did not resize");
            runOnMainSync(()->activity.setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_PORTRAIT));Thread.sleep(600);
        });
        check("sameOriginNavigationPolicy",()->{
            require(!HubAddress.sameOrigin(qa,"http://127.0.0.1.evil:59035/"),"Suffix accepted");
            require(!HubAddress.sameOrigin(qa,"javascript:alert(1)"),"JavaScript URL accepted");
            runOnMainSync(()->{require(!activity.web.getSettings().getAllowFileAccess(),"File access enabled");require(!activity.web.getSettings().getAllowContentAccess(),"Content access enabled");});
        });
        check("connectionFailureAndRecovery",()->{
            connect("http://127.0.0.1:59999/");long end=System.currentTimeMillis()+10000;AtomicReference<Boolean> shown=new AtomicReference<>(false);
            do{runOnMainSync(()->shown.set(activity.findViewById(R.id.hub_error).getVisibility()==View.VISIBLE));if(shown.get())break;Thread.sleep(150);}while(System.currentTimeMillis()<end);
            require(shown.get(),"Native connection error missing");connect(qa);waitJs("location.href.startsWith('"+qa+"') && document.title.includes('BlackFox') && !document.querySelector('#authOverlay')");
        });
        check("productionHttpsReachableWithoutLogin",()->{
            String live=args.getString("httpsHub","");require(!live.isEmpty(),"httpsHub argument missing");
            connect(live);waitJs("location.href.startsWith('"+live+"') && document.title.includes('BlackFox') && (!!document.querySelector('#auPass') || (typeof State!=='undefined' && State.you && State.you.role))");
            runOnMainSync(()->require(activity.findViewById(R.id.hub_error).getVisibility()!=View.VISIBLE,"HTTPS error"));
        });
        runOnMainSync(()->activity.setRequestedOrientation(ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED));
        Bundle result=new Bundle();result.putString("stream","\nBlackFox device acceptance: "+(current-failures)+" passed, "+failures+" failed.\n");
        finish(failures==0?Activity.RESULT_OK:Activity.RESULT_CANCELED,result);
    }
    private void releaseSmoke(){
        activity=(MainActivity)startActivitySync(new Intent(getTargetContext(),MainActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK|Intent.FLAG_ACTIVITY_CLEAR_TASK));
        check("releaseRejectsCleartext",()->{
            runOnMainSync(()->{activity.showSetup();((EditText)activity.findViewById(R.id.hub_address)).setText("");});
            capture("android-connection.png");
            connect("http://127.0.0.1:59035/");
            runOnMainSync(()->require(((EditText)activity.findViewById(R.id.hub_address)).getError()!=null,"Release accepted HTTP"));
        });
        check("releaseProductionHttps",()->{
            String live=args.getString("httpsHub","");require(!live.isEmpty(),"httpsHub missing");connect(live);
            waitJs("location.href.startsWith('"+live+"') && document.readyState==='complete' && document.title.includes('BlackFox') && document.body.innerText.length>80 && (!!document.querySelector('#auPass') || (typeof State!=='undefined' && State.you && State.you.role))");
            runOnMainSync(()->require(activity.findViewById(R.id.hub_error).getVisibility()!=View.VISIBLE,"HTTPS failed"));
            require(Boolean.TRUE.equals(js("document.documentElement.scrollWidth<=window.innerWidth+2")),"Viewport overflow");
            capture("android-live-hub.png");
        });
        Bundle result=new Bundle();result.putString("stream","\nBlackFox release acceptance: "+(current-failures)+" passed, "+failures+" failed.\n");finish(failures==0?Activity.RESULT_OK:Activity.RESULT_CANCELED,result);
    }
    private void capture(String name)throws Exception{
        Thread.sleep(350);
        android.graphics.Bitmap bitmap=getUiAutomation().takeScreenshot();
        if(bitmap!=null){try(java.io.FileOutputStream out=new java.io.FileOutputStream(new java.io.File(getTargetContext().getExternalFilesDir(null),name))){bitmap.compress(android.graphics.Bitmap.CompressFormat.PNG,100,out);}finally{bitmap.recycle();}}
    }
}
