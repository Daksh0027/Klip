use ort::{session::Session, value::Tensor};
use std::{error::Error, path::PathBuf, time::Instant};
use tokenizers::Tokenizer;
use windows_sys::Win32::System::{ProcessStatus::*, Threading::GetCurrentProcess};

type Result<T> = std::result::Result<T, Box<dyn Error + Send + Sync>>;

fn memory(stage: &str) {
    let mut info: PROCESS_MEMORY_COUNTERS_EX = Default::default();
    let size = size_of_val(&info) as u32;
    unsafe {
        assert_ne!(
            GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut info).cast(), size),
            0
        );
    }
    println!(
        "{stage}: WS={} private={}",
        info.WorkingSetSize, info.PrivateUsage
    );
}

fn embed(model: &mut Session, tokenizer: &Tokenizer, text: &str) -> Result<Vec<f32>> {
    // One unpadded short sequence. Every token participates in pooling.
    let input = tokenizer.encode(text, true)?;
    let len = input.len();
    let tensor = |v: &[u32]| {
        Tensor::from_array((
            [1, len],
            v.iter().copied().map(i64::from).collect::<Vec<_>>(),
        ))
    };
    let out = model.run(ort::inputs! {
        "input_ids"=>tensor(input.get_ids())?,
        "attention_mask"=>tensor(input.get_attention_mask())?,
        "token_type_ids"=>tensor(input.get_type_ids())?
    })?;
    let (_, floats) = out["last_hidden_state"].try_extract_tensor::<f32>()?;
    assert_eq!(floats.len(), len * 384);
    let mut sum = vec![0f32; 384];
    for row in floats.chunks_exact(384) {
        for (a, b) in sum.iter_mut().zip(row) {
            *a += b;
        }
    }
    let norm = sum.iter().map(|x| x * x).sum::<f32>().sqrt();
    assert!(norm.is_finite() && norm > 0.);
    Ok(sum.into_iter().map(|x| x / norm).collect())
}

fn main() -> Result<()> {
    memory("start");
    let start = Instant::now();
    let dll =
        PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/onnxruntime.dll");
    let env = ort::init_from(dll)?.build()?;
    {
        let tokenizer = Tokenizer::from_file("target/probes/tokenizer.json")?;
        let mut model = Session::builder(&env)?
            .with_intra_threads(2)
            .map_err(|e| e.to_string())?
            .with_inter_threads(1)
            .map_err(|e| e.to_string())?
            .with_memory_pattern(false)
            .map_err(|e| e.to_string())?
            .commit_from_file("target/probes/model.onnx")?;
        println!("load {:?}", start.elapsed());
        memory("loaded");
        let a = embed(
            &mut model,
            &tokenizer,
            "Connection reset by peer during deploy",
        )?;
        println!("cold through first {:?}", start.elapsed());
        let warm = Instant::now();
        let b = embed(&mut model, &tokenizer, "Socket error in deployment")?;
        println!(
            "warm {:?}, cosine {:.5}",
            warm.elapsed(),
            a.iter().zip(b).map(|(x, y)| x * y).sum::<f32>()
        );
        memory("warm");
    }
    drop(env);
    memory("dropped");
    std::thread::sleep(std::time::Duration::from_secs(5));
    memory("after 5s");
    Ok(())
}
