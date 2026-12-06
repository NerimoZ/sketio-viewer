/* Standalone editor-control experiment, not a feature-complete Sketio build.
 * Usage: engine-probe.exe <ASCII fixture> 7 <wrap:0|1>
 * Run in an interactive Windows x64 desktop next to the built Scintilla.dll.
 * Tests full-text component loading, not an already integrated alternative.
 */
#ifndef UNICODE
#define UNICODE
#endif
#ifndef _UNICODE
#define _UNICODE
#endif
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <richedit.h>
#include <psapi.h>
#include <stdio.h>
#include <stdlib.h>
#include <stdint.h>
#include <string.h>
#include "Scintilla.h"

static const wchar_t top_class[]=L"SketioBenchHost";
static LRESULT CALLBACK wnd(HWND h,UINT m,WPARAM w,LPARAM l) {
 if (m==WM_DESTROY) { PostQuitMessage(0); return 0; }
 return DefWindowProcW(h,m,w,l);
}
static LONGLONG ticks(void){LARGE_INTEGER t;QueryPerformanceCounter(&t);return t.QuadPart;}
static double span(LONGLONG a,LONGLONG b){LARGE_INTEGER q;QueryPerformanceFrequency(&q);return 1e3*(double)(b-a)/(double)q.QuadPart;}
struct src {const char *bytes; size_t len; size_t at;};
static DWORD CALLBACK fill(DWORD_PTR cookie,LPBYTE b,LONG n,LONG *got){
 struct src *s=(struct src *)cookie;size_t count=(size_t)n;
 if(count>s->len-s->at)count=s->len-s->at;
 memcpy(b,s->bytes+s->at,count);s->at+=count;*got=(LONG)count;return 0;
}
static char *load(const wchar_t *path,size_t *n){
 FILE *f=_wfopen(path,L"rb");if(!f)return NULL;
 fseek(f,0,SEEK_END);long z=ftell(f);rewind(f);
 if(z<0 || z>1024*1024*192L){fclose(f);return NULL;}
 *n=(size_t)z;char *b=malloc(*n+1);
 if(!b){fclose(f);return NULL;}
 size_t got=fread(b,1,*n,f);fclose(f);
 if(got!=*n){free(b);return NULL;}b[*n]=0;return b;
}
/* RTF is the faster interop path actually shipped by Sketio. The
 * diagnostic materializes the RTF outside the native control, charging
 * the conversion to the same timer (its buffer is freed before first paint). */
static char *ascii_rtf(const char *text, size_t n, size_t *written) {
 const char header[]="{\\rtf1\\ansi\\ansicpg1252\\deff0{\\fonttbl{\\f0\\fnil Segoe UI;}}\\f0\\fs22 ";
 const char ending[]="\\par}";
 char *body=malloc(5*n+sizeof(header)+sizeof(ending));
 if(!body)return NULL;
 char *at=body;
 memcpy(at,header,sizeof(header)-1);at+=sizeof(header)-1;
 for(size_t i=0;i<n;++i){
  unsigned char ch=(unsigned char)text[i];
  if(ch=='\r'||ch=='\n'){
   if(ch=='\r'&&i+1<n&&text[i+1]=='\n')++i;
   memcpy(at,"\\par\n",5);at+=5;
  }else if(ch=='\t'){
   memcpy(at,"\\tab ",5);at+=5;
  }else if(ch>=32&&ch<127){
   if(ch=='{'||ch=='}'||ch=='\\')*at++='\\';
   *at++=(char)ch;
  }else{free(body);return NULL;}
 }
 memcpy(at,ending,sizeof(ending)-1);at+=sizeof(ending)-1;
 *written=(size_t)(at-body);
 return body;
}
static int eq_eol(const wchar_t *a,const wchar_t *b){
 while(*a&&*b) {
  wchar_t x=*a++,y=*b++;
  if(x==L'\r'){if(*a==L'\n')a++;x=L'\n';}
  if(y==L'\r'){if(*b==L'\n')b++;y=L'\n';}
  if(x!=y)return 0;
 }
 return !*a&&!*b;
}
static int child(const wchar_t *mode,const wchar_t *path,int wrap,LONGLONG launched,int run){
 int sci=!wcscmp(mode,L"scintilla");size_t n=0;char *bytes=load(path,&n);
 if(!bytes)return 2;
 HMODULE module=sci?LoadLibraryExW(L"Scintilla.dll",NULL,LOAD_LIBRARY_SEARCH_APPLICATION_DIR):
                    LoadLibraryExW(L"msftedit.dll",NULL,LOAD_LIBRARY_SEARCH_SYSTEM32);
 if(!module)return 3;
 if(sci)fprintf(stderr,"Scintilla DLL ready; create control.\n");
 HINSTANCE inst=GetModuleHandleW(NULL); WNDCLASSW wc={0};
 wc.lpfnWndProc=wnd;wc.hInstance=inst;wc.lpszClassName=top_class;
 if(!RegisterClassW(&wc))return 4;
 HWND host=CreateWindowExW(0,top_class,L"Control load benchmark",WS_OVERLAPPEDWINDOW,
                 80,80,900,650,NULL,NULL,inst,NULL);
 DWORD style=WS_CHILD|WS_VISIBLE|WS_VSCROLL|(wrap?0:WS_HSCROLL);
 HWND ctl=CreateWindowExW(0,sci?L"Scintilla":L"RICHEDIT50W",L"",
                 style|(sci?0:ES_MULTILINE|ES_NOHIDESEL|ES_AUTOVSCROLL|(wrap?0:ES_AUTOHSCROLL)),
                 0,0,880,610,host,NULL,inst,NULL);
 if(!host||!ctl)return 5;
 SendMessageW(ctl,WM_SETREDRAW,FALSE,0);
 if(sci){
   /* Use the ordinary document created by the control, including its
    * native style and undo support. This is diagnostic, not a stripped mode. */
   SendMessageW(ctl,SCI_SETCODEPAGE,SC_CP_UTF8,0);
   SendMessageW(ctl,SCI_STYLESETFONT,STYLE_DEFAULT,(LPARAM)"Segoe UI");
   SendMessageW(ctl,SCI_STYLESETSIZE,STYLE_DEFAULT,11);
   SendMessageW(ctl,SCI_STYLECLEARALL,0,0);
   for (int margin=0;margin<5;margin++) SendMessageW(ctl,SCI_SETMARGINWIDTHN,margin,0);
   SendMessageW(ctl,SCI_SETHSCROLLBAR,!wrap,0);
   SendMessageW(ctl,SCI_SETUNDOCOLLECTION,0,0);
 }else{
   SendMessageW(ctl,EM_EXLIMITTEXT,0,192L*1024*1024);
   SendMessageW(ctl,EM_SETTARGETDEVICE,0,wrap?0:1);
   CHARFORMATW cf={0};
   cf.cbSize=sizeof(cf);cf.dwMask=CFM_FACE|CFM_SIZE;cf.yHeight=220;
   wcscpy(cf.szFaceName,L"Segoe UI");
   SendMessageW(ctl,EM_SETCHARFORMAT,SCF_DEFAULT,(LPARAM)&cf);
 }
 if(sci)fprintf(stderr,"Scintilla control ready; start whole-document load.\n");
 LONGLONG begin=ticks();
 if(sci){
   SendMessageW(ctl,SCI_SETTEXT,0,(LPARAM)bytes);
   SendMessageW(ctl,SCI_SETUNDOCOLLECTION,1,0);
   SendMessageW(ctl,SCI_SETSAVEPOINT,0,0);
   SendMessageW(ctl,SCI_SETWRAPMODE,wrap?SC_WRAP_WORD:SC_WRAP_NONE,0);
   SendMessageW(ctl,SCI_GOTOPOS,0,0);
   SendMessageW(ctl,SCI_SETFIRSTVISIBLELINE,0,0);
   SendMessageW(ctl,SCI_SETXOFFSET,0,0);
 }else{
   size_t nrtf=0;char *rtf=ascii_rtf(bytes,n,&nrtf);
   if(!rtf)return 6;
   struct src s={rtf,nrtf,0};EDITSTREAM e={(DWORD_PTR)&s,0,fill};
   SendMessageW(ctl,EM_STREAMIN,SF_RTF,(LPARAM)&e);
   free(rtf);
   if(e.dwError || s.at!=nrtf)return 6;
   SendMessageW(ctl,EM_EMPTYUNDOBUFFER,0,0);
 }
 LONGLONG ready=ticks();
 SendMessageW(ctl,WM_SETREDRAW,TRUE,0);
 ShowWindow(host,SW_SHOW);UpdateWindow(host);UpdateWindow(ctl);
 LONGLONG paint=ticks();
 if(sci)fprintf(stderr,"Scintilla loaded and painted; check full bytes and undo.\n");
 PROCESS_MEMORY_COUNTERS_EX pm={0};pm.cb=sizeof(pm);GetProcessMemoryInfo(GetCurrentProcess(),(PROCESS_MEMORY_COUNTERS*)&pm,sizeof(pm));
 int ok=0;
 if(sci){
   LRESULT m=SendMessageW(ctl,SCI_GETLENGTH,0,0);
   const char *c=(const char *)SendMessageW(ctl,SCI_GETCHARACTERPOINTER,0,0);
   ok=m>=0&&(size_t)m==n&&c&&memcmp(c,bytes,n)==0;
   if(ok&&n) {
     SendMessageW(ctl,SCI_GOTOPOS,n,0);
     SendMessageW(ctl,SCI_INSERTTEXT,n,(LPARAM)"!");
     ok=SendMessageW(ctl,SCI_GETLENGTH,0,0)==m+1&&SendMessageW(ctl,SCI_GETCHARAT,n,0)=='!';
     SendMessageW(ctl,SCI_UNDO,0,0);
     c=(const char *)SendMessageW(ctl,SCI_GETCHARACTERPOINTER,0,0);
     ok=ok&&SendMessageW(ctl,SCI_GETLENGTH,0,0)==m&&c&&memcmp(c,bytes,n)==0;
   }
 }else{
   int len=MultiByteToWideChar(CP_UTF8,MB_ERR_INVALID_CHARS,bytes,(int)n,NULL,0);
   wchar_t *expected=calloc((size_t)len+1,sizeof(wchar_t));
   wchar_t *actual=calloc(2*(size_t)len+2,sizeof(wchar_t));
   if(len>0&&expected&&actual){
      MultiByteToWideChar(CP_UTF8,MB_ERR_INVALID_CHARS,bytes,(int)n,expected,len);
      GETTEXTEX req={(DWORD)((2*(size_t)len+2)*sizeof(wchar_t)),GT_DEFAULT,1200,NULL,NULL};
      SendMessageW(ctl,EM_GETTEXTEX,(WPARAM)&req,(LPARAM)actual);
      ok=eq_eol(expected,actual);
   }
   free(expected);free(actual);
 }
 printf("%ls,%d,%d,%zu,%.3f,%.3f,%.3f,%zu,%zu,%d\n",mode,run,wrap,n,
        span(begin,ready),span(launched,ready),span(launched,paint),
        pm.WorkingSetSize,pm.PeakPagefileUsage,ok);
 fflush(stdout);
 DestroyWindow(host);free(bytes);
 return ok?0:9;
}
int wmain(int argc,wchar_t **argv){
 if(argc==7&&!wcscmp(argv[1],L"--child"))return child(argv[2],argv[3],_wtoi(argv[4]),_wtoi64(argv[5]),_wtoi(argv[6]));
 if(argc!=4){fprintf(stderr,"win_measure.exe <UTF-8 fixture> 7 <wrap:0|1>\n");return 1;}
 wchar_t exe[MAX_PATH],f[8192],cmd[20000];
 if(!GetModuleFileNameW(NULL,exe,MAX_PATH)||!GetFullPathNameW(argv[1],8192,f,NULL))return 7;
 int reps=_wtoi(argv[2]),wrap=_wtoi(argv[3]);
 puts("control,sample,wrap,bytes,install_ms,full_ready_ms,first_paint_ms,working_set_bytes,peak_commit_bytes,ok");fflush(stdout);
 for(int i=0;i<=reps;i++)for(int j=0;j<2;j++){
   const wchar_t *mode=(i+j)%2?L"scintilla":L"richedit";
   STARTUPINFOW si={0};si.cb=sizeof(si);PROCESS_INFORMATION pi={0};LONGLONG start=ticks();
   _snwprintf(cmd,20000,L"\"%ls\" --child %ls \"%ls\" %d %lld %d",exe,mode,f,wrap,(long long)start,i);
   if(!CreateProcessW(exe,cmd,NULL,NULL,TRUE,0,NULL,NULL,&si,&pi))return 10;
   if(WaitForSingleObject(pi.hProcess,180000)!=WAIT_OBJECT_0){TerminateProcess(pi.hProcess,11);return 11;}
   DWORD code=0; GetExitCodeProcess(pi.hProcess,&code); CloseHandle(pi.hThread);CloseHandle(pi.hProcess);
   if(code){fprintf(stderr,"child %ls failed %lu\n",mode,code);return (int)code;}
 }
 return 0;
}
