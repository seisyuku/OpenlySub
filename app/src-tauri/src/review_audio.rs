use openlysub_core::session::{Asr, Transcript};
use std::{ffi::c_void,path::{Path,PathBuf},sync::mpsc,time::Duration};
use libloading::Library;
use sha2::{Digest,Sha256};

pub const ID:&str="yamnet";
const WINDOW:usize=15600;
const CLASSES:usize=521;
const DLL_HASH:&str="9276854d68ed626d627686db67b65d3e7fef518e9a55aad51e4f5ff407d2f241";
const MODEL_HASH:&str="4d8b4a53282dc83ef04e3e7dbc4fbc98082e34e44ed798e16c3a0cdd4c584faf";
type Ptr=*mut c_void;
type Delete=unsafe extern "C" fn(Ptr);
struct Handle(Ptr,Delete);
impl Drop for Handle { fn drop(&mut self){unsafe{(self.1)(self.0)}} }

// Drop interpreter before model, model before its bytes and all handles before the DLL.
struct Net {
 interpreter:Handle, _delegate:Handle, _model:Handle, _bytes:Vec<u8>, _lib:Library,
 input:Ptr, output:Ptr,
 copy_in:unsafe extern "C" fn(Ptr,*const f32,usize)->i32,
 invoke:unsafe extern "C" fn(Ptr)->i32,
 copy_out:unsafe extern "C" fn(Ptr,*mut f32,usize)->i32,
}
impl Net{
 fn load(dir:&Path)->Option<Self>{
  let file=dir.join("yamnet.tflite");
  if file.metadata().ok()?.len()!=4126810{return None;}
  let bytes=std::fs::read(file).ok()?;
  if Sha256::digest(&bytes).iter().map(|b|format!("{b:02x}")).collect::<String>()!=MODEL_HASH{return None;}
  let dll=std::env::current_exe().ok()?.parent()?.join("libLiteRt.dll");
  if !super::download::verified(&dll,7001088,DLL_HASH).ok()?{return None;}
  // Stable TfLite C ABI. Resolve only from the pinned application-local DLL.
  unsafe {
   #[cfg(windows)]
   let lib:Library=libloading::os::windows::Library::load_with_flags(dll,0x00000800|0x00000100).ok()?.into();
   #[cfg(not(windows))]
   let lib=Library::new(dll).ok()?;
   macro_rules! sym { ($name:literal,$ty:ty) => { *lib.get::<$ty>(concat!("TfLite",$name).as_bytes()).ok()? }; }
   let dm=sym!("ModelDelete",Delete);
   let di=sym!("InterpreterDelete",Delete);
   let dop=sym!("InterpreterOptionsDelete",Delete);
   let m=sym!("ModelCreate",unsafe extern "C" fn(*const u8,usize)->Ptr)(bytes.as_ptr(),bytes.len());
   if m.is_null(){return None;}
   let model=Handle(m,dm);
   let opts=sym!("InterpreterOptionsCreate",unsafe extern "C" fn()->Ptr)();
   if opts.is_null(){return None;}
   let options=Handle(opts,dop);
   sym!("InterpreterOptionsSetNumThreads",unsafe extern "C" fn(Ptr,i32))(opts,2);
   // The bare C interpreter does not enable XNNPACK automatically.
   let dx=sym!("XNNPackDelegateDelete",Delete);
   let x=sym!("XNNPackDelegateCreate",unsafe extern "C" fn(Ptr)->Ptr)(std::ptr::null_mut());
   if x.is_null(){return None;}
   let delegate=Handle(x,dx);
   sym!("InterpreterOptionsAddDelegate",unsafe extern "C" fn(Ptr,Ptr))(opts,x);
   let i=sym!("InterpreterCreate",unsafe extern "C" fn(Ptr,Ptr)->Ptr)(m,opts);
   drop(options);
   if i.is_null(){return None;}
   let interpreter=Handle(i,di);
   if sym!("InterpreterAllocateTensors",unsafe extern "C" fn(Ptr)->i32)(i)!=0{return None;}
   let input=sym!("InterpreterGetInputTensor",unsafe extern "C" fn(Ptr,i32)->Ptr)(i,0);
   let output=sym!("InterpreterGetOutputTensor",unsafe extern "C" fn(Ptr,i32)->Ptr)(i,0);
   let size=sym!("TensorByteSize",unsafe extern "C" fn(Ptr)->usize);
   if input.is_null()||output.is_null()||size(input)!=WINDOW*4||size(output)!=CLASSES*4{return None;}
   Some(Self{input,output,interpreter,_delegate:delegate,_model:model,_bytes:bytes,
    copy_in:sym!("TensorCopyFromBuffer",unsafe extern "C" fn(Ptr,*const f32,usize)->i32),
    invoke:sym!("InterpreterInvoke",unsafe extern "C" fn(Ptr)->i32),
    copy_out:sym!("TensorCopyToBuffer",unsafe extern "C" fn(Ptr,*mut f32,usize)->i32),_lib:lib})
  }
 }
 fn score(&mut self,x:&[f32])->Option<f32>{
  if x.is_empty()||x.len()>32000{return None;}
  let mut padded=vec![];
  let samples=if x.len()<WINDOW {
   padded.resize(WINDOW,0.0);
   let start=(WINDOW-x.len())/2;
   padded[start..start+x.len()].copy_from_slice(x); &padded[..]
  }else{x};
  let last=samples.len()-WINDOW;
  let mut best=0.0_f32;
  for offset in (0..last).step_by(7680).chain(std::iter::once(last)){
   let mut y=[0.0_f32;CLASSES];
   let window=&samples[offset..offset+WINDOW];
   // The pinned YAMNet label list starts with Speech.
   unsafe {
    if (self.copy_in)(self.input,window.as_ptr(),WINDOW*4)!=0 ||
       (self.invoke)(self.interpreter.0)!=0 ||
       (self.copy_out)(self.output,y.as_mut_ptr(),CLASSES*4)!=0{return None;}
   }
   if !(0.0..=1.0).contains(&y[0]){return None;}
   best=best.max(y[0]);
  }
  Some(best)
 }
}
struct Worker{send:mpsc::SyncSender<Vec<f32>>,recv:mpsc::Receiver<f32>,first:bool}
impl Worker{
 fn start(dir:PathBuf)->std::io::Result<Self>{
  let (send,rx)=mpsc::sync_channel::<Vec<f32>>(1);
  let (tx,recv)=mpsc::sync_channel(1);
  std::thread::Builder::new().name("yamnet".into()).spawn(move||{
   let Some(mut net)=Net::load(&dir) else{return};
   for data in rx{
    let Some(value)=net.score(&data) else{break};
    if tx.send(value).is_err(){break;}
   }
  })?;
  Ok(Self{send,recv,first:true})
 }
 fn score(&mut self,x:&[f32])->Option<f32>{
  self.send.try_send(x.to_vec()).ok()?;
  let timeout=if std::mem::take(&mut self.first){1200}else{250};
  self.recv.recv_timeout(Duration::from_millis(timeout)).ok()
 }
}
#[derive(Default)]
pub(crate) struct Filter{
 dir:PathBuf,worker:Option<Worker>,failed:bool,pub(crate) warning:bool,pub(crate) removed:usize,
}
impl Filter{
 pub(crate) fn new(dir:PathBuf)->Self{ Self{dir,..Self::default()} }
 fn fail(&mut self){self.worker=None;self.failed=true;self.warning=true;}
 pub(crate) fn enable(&mut self,on:bool){
  if !on{self.worker=None;self.failed=false;return;}
  if self.worker.is_none() && !self.failed{
   match Worker::start(self.dir.clone()){Ok(w)=>self.worker=Some(w),Err(_)=>self.fail()}
  }
  if let Some(w)=&self.worker{
   if let Err(mpsc::TryRecvError::Disconnected)=w.recv.try_recv(){self.fail()}
  }
 }
}
#[test]
#[ignore="needs pinned model and application-local LiteRT"]
fn yamnet_native(){
 let dir=PathBuf::from(std::env::var_os("YAM_TEST_DIR").unwrap());
 assert!(Net::load(&dir.join("missing")).is_none());
 for _ in 0..3{
  let mut net=Net::load(&dir).expect("load native");
  for n in [1,15599,15600,15601,23280,32000]{
   let score=net.score(&vec![0.0;n]).unwrap();
   assert!(score<0.02,"{score}");
  }
  assert!(net.score(&[]).is_none());
  assert!(net.score(&[0.;32001]).is_none());
 }
}


fn candidate(text:&str,n:usize)->bool{
    if n==0 || n>32000 { return false; }
    let t:String=text.chars().filter(|c|c.is_alphanumeric()).collect();
    t=="うん" || t=="うわ" || (t.chars().count()>=3 &&
        t.starts_with(['フ','ハ','あ','ア','う','ウ','え','エ','オ','お']) &&
        t.chars().all(|c|Some(c)==t.chars().next()))
}

pub(crate) struct Filtered<'a>(pub &'a mut dyn Asr,pub &'a mut Filter);
impl Asr for Filtered<'_>{
    fn transcribe(&mut self,x:&[f32],lang:Option<&str>,prompt:&str)->Result<Transcript,String>{
        let mut t=self.0.transcribe(x,lang,prompt)?;
        if self.1.worker.is_some() && t.lang=="ja" && candidate(&t.text,x.len()){
            match self.1.worker.as_mut().and_then(|w|w.score(x)){
                Some(s) if s<0.02=>{self.1.removed+=1;t.text.clear();t.word_starts.clear();t.word_ends.clear();}
                Some(_)=>(),
                None=>self.1.fail(),
            }
        }
        Ok(t)
    }
}
#[test]
fn review_filter_scope(){
    for t in ["フフフフ。","うわ!","うん。"]{assert!(candidate(t,32000));}
    for t in ["えっ?","はい","うわ、逃げろ","センシ!",""]{assert!(!candidate(t,24000));}
    assert!(!candidate("うん",32001));
}


#[cfg(test)]
impl Filter{
 pub(crate) fn worker_ready_for_test(&mut self)->bool{
  self.worker.as_mut().and_then(|w|w.score(&[0.0;15600])).is_some_and(|s|s<0.02)
 }
}


#[test]
#[ignore="uses the pinned local YAMNet sample"]
fn yamnet_repair(){
 let dir=PathBuf::from(std::env::var_os("YAM_TEST_DIR").unwrap());
 let scratch=std::env::temp_dir().join(format!("yamnet-{}-修復",std::process::id()));
 std::fs::create_dir(&scratch).unwrap();
 let r=openlysub_core::registry::Registry::parse(include_str!("../../models.json")).unwrap();
 let m=r.get(ID).unwrap();
 let file=scratch.join(&m.file);
 let mut bytes=std::fs::read(dir.join(&m.file)).unwrap();
 std::fs::write(scratch.join("yamnet.tflite.part"),&bytes).unwrap();
 bytes[0]^=1;
 std::fs::write(&file,bytes).unwrap();
 assert!(Net::load(&scratch).is_none());
 super::download::fetch(m,&scratch,&mut |_,_|{}).unwrap();
 let mut filter=Filter::new(scratch.clone());
 for _ in 0..3{
  filter.enable(true);
  assert!(filter.worker_ready_for_test());
  filter.enable(false);
  assert!(filter.worker.is_none() && !filter.warning);
 }
 std::fs::remove_file(file).unwrap();
 std::fs::remove_dir(scratch).unwrap();
}
